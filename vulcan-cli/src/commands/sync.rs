use crate::cli::{ManagedDirectoryProfileArg, NetworkNotificationModeArg};
use crate::output::print_json;
use crate::{
    selected_permission_guard, Cli, CliError, OutputFormat, SyncCommand, SyncDeviceCommand,
    SyncForgeCommand, SyncScheduleCommand, SyncSelectionArgs, SyncTransportCommand,
    TermuxNetworkArg,
};
use serde::Serialize;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;
use vulcan_app::sync::{
    doctor_git_vault_for_profile, sync_git_vault_with_profile_and_progress, GitBranchSync,
    GitBranchSyncAction, GitDeviceBackupOutcome, GitPlatformProfile, GitRemote, GitSyncObserver,
    GitSyncObserverError, GitSyncOptions, GitSyncOutcome, GitSyncPhase, GitSyncProgress,
    GitSyncReport, SyncContentProfile, SyncDoctorReport, SyncDoctorSeverity, VaultSyncReport,
};
use vulcan_app::sync_conflicts::{
    get_sync_conflict, list_sync_conflicts, SyncConflictDetailReport, SyncConflictListReport,
    SyncConflictResolutionState,
};
use vulcan_app::sync_devices::{
    fetch_sync_device_backup, list_sync_device_backups_with_observation, remove_sync_device_backup,
    set_sync_device_name, GitSyncDeviceIdKind, SyncDeviceFetchReport, SyncDeviceListReport,
    SyncDeviceOptions, SyncDeviceRecoveryStatus, SyncDeviceRelation,
    SyncDeviceRemoteObservationState, SyncDeviceRemoveReport,
};
use vulcan_app::sync_failures::{SyncFailureLog, SyncFailureOrigin, SyncFailureRecord};
use vulcan_app::sync_registration::{
    register_placeholder, revoke_registration, unregister_registration, RegistrationAction,
    RegistrationChangeReport, RegistrationListReport, RegistrationObservation, RegistrationStatus,
};
use vulcan_core::Verbosity;
use vulcan_core::{
    resolve_permission_profile, vulcan_user_data_dir, PermissionGuard, ProfilePermissionGuard,
    VaultPaths,
};
use vulcan_daemon::companion::SyncSelectionRequest;
use vulcan_daemon::companion::WikiActivityOutcome;
use vulcan_daemon::process::{
    request_queued_sync, request_sync_job, request_wiki_activity, DaemonProcessContext,
    QueuedSyncError,
};
use vulcan_daemon::registry::{
    ManagedDirectoryProfile, NetworkNotificationMode, UpdateWikiRequest, WikiId, WikiRegistration,
    WikiRegistry,
};
use vulcan_daemon::sync::{sync_registered_wikis, RegisteredSyncReport, RegisteredSyncSelection};
use vulcan_daemon::termux_scheduler::{
    apply_termux_sync, load_termux_sync_plan, plan_termux_sync, TermuxNetwork, TermuxSyncAction,
    TermuxSyncInstallOptions, TermuxSyncReport, TermuxSyncUpdate,
};

pub(crate) fn handle_sync_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SyncCommand,
) -> Result<(), CliError> {
    if matches!(command, SyncCommand::Clone { .. }) {
        return handle_sync_clone(cli, command);
    }
    if let Some(result) = handle_non_cycle_sync_command(cli, paths, command) {
        return result;
    }
    if let SyncCommand::Run {
        selection,
        queue: true,
        ..
    } = command
    {
        return handle_queued_sync_run(cli, paths, selection);
    }
    let status = matches!(command, SyncCommand::Status { .. });
    let (options, selection, profile) = match command {
        SyncCommand::Run {
            selection,
            target,
            profile,
            max_retries,
            git_timeout_seconds,
            dry_run,
            queue: _,
        } => (
            GitSyncOptions {
                remote: GitRemote::parse(&target.remote).map_err(CliError::operation)?,
                max_retries: *max_retries,
                command_timeout: Duration::from_secs(*git_timeout_seconds),
                dry_run: *dry_run,
                ..GitSyncOptions::default()
            },
            registered_selection(selection)?,
            *profile,
        ),
        SyncCommand::Status {
            selection,
            target,
            profile,
        } => (
            GitSyncOptions {
                remote: GitRemote::parse(&target.remote).map_err(CliError::operation)?,
                dry_run: true,
                ..GitSyncOptions::default()
            },
            registered_selection(selection)?,
            *profile,
        ),
        _ => unreachable!(),
    };
    if let Some(selection) = selection {
        if profile.is_some() {
            return Err(CliError::operation(
                "`--profile` applies to direct sync only; registered wikis use their stored profile",
            ));
        }
        let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
        let report =
            sync_registered_wikis(&registry, &selection, &options, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
        if !options.dry_run {
            record_registered_failures(&report);
        }
        print_registered_report_and_problems(cli.output, &report, status)?;
        if report.failed > 0 || report.conflicted > 0 || report.incomplete > 0 {
            return Err(CliError::issues(format!(
                "{} registered sync operation(s) failed, {} remain conflicted, and {} inspections were incomplete",
                report.failed, report.conflicted, report.incomplete
            )));
        }
        return Ok(());
    }
    selected_permission_guard(cli, paths)?
        .check_git()
        .map_err(CliError::operation)?;
    let mut observer = CliSyncProgress::new(
        options.max_retries.max(1),
        progress_mode(cli.output, cli.verbosity(), io::stderr().is_terminal()),
    );
    let profile = match profile.unwrap_or(ManagedDirectoryProfileArg::Knowledge) {
        ManagedDirectoryProfileArg::Knowledge => SyncContentProfile::Knowledge,
        ManagedDirectoryProfileArg::FilesOnly => SyncContentProfile::FilesOnly,
    };
    let result = sync_git_vault_with_profile_and_progress(paths, &options, &mut observer, profile);
    observer.finish();
    if let (Err(error), false) = (&result, options.dry_run) {
        record_direct_failure(paths, error);
    }
    let report = result.map_err(CliError::operation)?;
    let problems = if status {
        direct_open_problems(paths)
    } else {
        Vec::new()
    };
    if status && cli.output == OutputFormat::Json {
        return print_json(&with_problems(&report, &problems)?);
    }
    print_sync_report(cli.output, cli.verbosity(), &report)?;
    print_open_problems(&problems);
    Ok(())
}

/// A registered sync report, and for `sync status` the daemon's open
/// problems of its wikis.
fn print_registered_report_and_problems(
    output: OutputFormat,
    report: &RegisteredSyncReport,
    status: bool,
) -> Result<(), CliError> {
    let problems = if status {
        read_open_problems(
            &report
                .items
                .iter()
                .map(|item| item.wiki_id.to_string())
                .collect(),
        )
    } else {
        Vec::new()
    };
    if status && output == OutputFormat::Json {
        return print_json(&with_problems(report, &problems)?);
    }
    print_registered_sync_report(output, report)?;
    print_open_problems(&problems);
    Ok(())
}

/// The JSON of a status report with the open problems added as an
/// optional `problems` field, left out when there are none.
fn with_problems<T: Serialize>(
    report: &T,
    problems: &[vulcan_daemon::problems::OpenProblem],
) -> Result<serde_json::Value, CliError> {
    let mut value = serde_json::to_value(report).map_err(CliError::operation)?;
    if let (false, Some(object)) = (problems.is_empty(), value.as_object_mut()) {
        object.insert(
            "problems".to_string(),
            serde_json::to_value(problems).map_err(CliError::operation)?,
        );
    }
    Ok(value)
}

fn direct_open_problems(paths: &VaultPaths) -> Vec<vulcan_daemon::problems::OpenProblem> {
    match crate::registered_directory_for_path(paths.vault_root()) {
        Ok(Some(registration)) => {
            read_open_problems(&std::iter::once(registration.id.to_string()).collect())
        }
        _ => Vec::new(),
    }
}

/// The open problems the daemon keeps for `wikis`, read from its state
/// directory so it works with the daemon stopped.
fn read_open_problems(
    wikis: &std::collections::BTreeSet<String>,
) -> Vec<vulcan_daemon::problems::OpenProblem> {
    let Some(state_root) = vulcan_core::vulcan_user_state_dir() else {
        return Vec::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    vulcan_daemon::problems::open_problems(&state_root, Some(wikis), now).unwrap_or_else(|error| {
        eprintln!("warning: could not read the daemon's sync problems: {error}");
        Vec::new()
    })
}

fn print_open_problems(problems: &[vulcan_daemon::problems::OpenProblem]) {
    if problems.is_empty() {
        return;
    }
    println!();
    println!("Open problems:");
    for problem in problems {
        let class = match problem.class {
            vulcan_daemon::problems::ProblemClass::NeedsYou => "needs you",
            vulcan_daemon::problems::ProblemClass::Persisting => "fixes itself",
            vulcan_daemon::problems::ProblemClass::Quiet => "quiet",
        };
        println!(
            "  {}: {} ({class}, opened {}, {})",
            problem.wiki_id,
            problem.what,
            crate::commands::daemon::format_age(problem.opened_unix_ms),
            if problem.notified {
                "notified"
            } else {
                "not notified yet"
            },
        );
        println!("    {}", problem.fix);
    }
}

/// One wiki's line in a `sync refresh` report.
#[derive(Debug, Clone, serde::Serialize)]
struct SyncRefreshEntry {
    wiki_id: String,
    outcome: WikiActivityOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    job_id: Option<String>,
    /// The job's state when the wait ended; `queued` or `running` means it
    /// was still going.
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<vulcan_app::sync::SyncJobState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct SyncRefreshReport {
    daemon: bool,
    wikis: Vec<SyncRefreshEntry>,
}

/// `sync refresh`: signal activity for each selected wiki, wait briefly for
/// the syncs it caused, and report. Never fails for sync outcomes, so agent
/// hooks and editors can run it unconditionally.
fn handle_sync_refresh(
    cli: &Cli,
    paths: &VaultPaths,
    selection: &SyncSelectionArgs,
    wait: Duration,
) -> Result<(), CliError> {
    let selected = registered_selection(selection)?;
    let explicit = matches!(selected, Some(RegisteredSyncSelection::Wiki(_)) | None);
    let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
    let ids: Vec<String> = match &selected {
        Some(RegisteredSyncSelection::Wiki(id)) => vec![id.as_str().to_string()],
        Some(RegisteredSyncSelection::Group(group)) => registry
            .list(Some(group))
            .map_err(CliError::operation)?
            .into_iter()
            .map(|status| status.registration.id.as_str().to_string())
            .collect(),
        Some(RegisteredSyncSelection::All) => registry
            .list(None)
            .map_err(CliError::operation)?
            .into_iter()
            .map(|status| status.registration.id.as_str().to_string())
            .collect(),
        None => {
            let registration = crate::registered_directory_for_path(paths.vault_root())?
                .ok_or_else(|| {
                    CliError::operation(
                        "`sync refresh` needs a registered wiki: name one, use `--group` or `--all`, or run it inside a registered vault",
                    )
                })?;
            vec![registration.id.as_str().to_string()]
        }
    };
    let context = DaemonProcessContext::user_default().map_err(CliError::operation)?;
    let mut reports = Vec::new();
    for id in &ids {
        match request_wiki_activity(&context, id) {
            Ok(report) => reports.push(report),
            Err(QueuedSyncError::NotRunning) => {
                return refresh_directly(cli, &registry, selected, paths);
            }
            // A refresh is advisory: report and carry on with the others.
            Err(error) => eprintln!("warning: could not refresh {id}: {error}"),
        }
    }
    let deadline = std::time::Instant::now() + wait;
    let mut entries = Vec::new();
    for report in reports {
        let mut job = report.job.clone();
        while let Some(current) = job.as_ref() {
            if !matches!(
                current.job.state,
                vulcan_app::sync::SyncJobState::Queued | vulcan_app::sync::SyncJobState::Running
            ) || std::time::Instant::now() >= deadline
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            match request_sync_job(&context, &current.job.id) {
                Ok(updated) => job = Some(updated),
                Err(_) => break,
            }
        }
        if report.outcome == WikiActivityOutcome::NotSynchronized && !explicit {
            continue;
        }
        entries.push(SyncRefreshEntry {
            wiki_id: report.wiki_id,
            outcome: report.outcome,
            job_id: job.as_ref().map(|job| job.job.id.clone()),
            state: job.as_ref().map(|job| job.job.state),
            detail: job.as_ref().and_then(|job| {
                job.job
                    .error
                    .as_ref()
                    .map(|error| error.message.clone())
                    .or_else(|| {
                        job.job
                            .status
                            .as_ref()
                            .and_then(|status| status.detail.clone())
                    })
            }),
        });
    }
    let report = SyncRefreshReport {
        daemon: true,
        wikis: entries,
    };
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    for entry in &report.wikis {
        println!("{}", sync_refresh_line(entry));
    }
    Ok(())
}

fn sync_refresh_line(entry: &SyncRefreshEntry) -> String {
    use vulcan_app::sync::SyncJobState as State;
    let wiki = &entry.wiki_id;
    let detail = entry.detail.as_deref().unwrap_or("no detail");
    match (entry.outcome, entry.state) {
        (WikiActivityOutcome::NotSynchronized, _) => format!("{wiki}: not synchronized with Git"),
        (WikiActivityOutcome::Paused, _) => format!(
            "{wiki}: automatic sync is paused; resume it with `vulcan sync resume {wiki}`"
        ),
        (_, Some(State::Queued | State::Running)) => {
            format!("{wiki}: sync still running in the daemon")
        }
        (_, Some(State::Succeeded) | None) => format!("{wiki}: up to date"),
        (_, Some(State::Paused)) => format!(
            "{wiki}: sync paused: {detail}. If local commits diverged from the upstream, run `git pull --rebase && git push` in the wiki, then `vulcan sync refresh {wiki}`"
        ),
        (_, Some(State::Conflicted)) => format!(
            "{wiki}: sync has an unresolved conflict; see `vulcan sync status {wiki}`"
        ),
        (_, Some(State::Failed)) => format!("{wiki}: sync failed: {detail}"),
        (_, Some(State::Cancelled)) => format!("{wiki}: sync was cancelled"),
    }
}

/// Without a daemon, `sync refresh` is a direct registered sync.
fn refresh_directly(
    cli: &Cli,
    registry: &WikiRegistry,
    selected: Option<RegisteredSyncSelection>,
    paths: &VaultPaths,
) -> Result<(), CliError> {
    let selection = match selected {
        Some(selection) => selection,
        None => RegisteredSyncSelection::Wiki(
            crate::registered_directory_for_path(paths.vault_root())?
                .ok_or_else(|| CliError::operation("`sync refresh` needs a registered wiki"))?
                .id,
        ),
    };
    let report = sync_registered_wikis(
        registry,
        &selection,
        &GitSyncOptions::default(),
        cli.permissions.as_deref(),
    )
    .map_err(CliError::operation)?;
    print_registered_sync_report(cli.output, &report)
}

/// `sync run --queue`: the daemon queues one retained job per selected wiki
/// and this process returns without running or waiting for any of them.
fn handle_queued_sync_run(
    cli: &Cli,
    paths: &VaultPaths,
    selection: &SyncSelectionArgs,
) -> Result<(), CliError> {
    if cli.permissions.is_some() {
        return Err(CliError::operation(
            "`--permissions` cannot narrow a queued sync; the daemon runs each wiki with its registration's permission profile",
        ));
    }
    let request = match registered_selection(selection)? {
        Some(RegisteredSyncSelection::Wiki(id)) => SyncSelectionRequest {
            wiki: Some(id.as_str().to_string()),
            group: None,
            all: false,
        },
        Some(RegisteredSyncSelection::Group(group)) => SyncSelectionRequest {
            wiki: None,
            group: Some(group),
            all: false,
        },
        Some(RegisteredSyncSelection::All) => SyncSelectionRequest {
            wiki: None,
            group: None,
            all: true,
        },
        None => {
            let registration = crate::registered_directory_for_path(paths.vault_root())?
                .ok_or_else(|| {
                    CliError::operation(
                        "`--queue` needs a registered wiki: name one, use `--group` or `--all`, or select a registered vault",
                    )
                })?;
            SyncSelectionRequest {
                wiki: Some(registration.id.as_str().to_string()),
                group: None,
                all: false,
            }
        }
    };
    let context = DaemonProcessContext::user_default().map_err(CliError::operation)?;
    let key = ulid::Ulid::new().to_string();
    let report = request_queued_sync(&context, &request, &key).map_err(|error| match error {
        QueuedSyncError::NotRunning => CliError::operation(
            "the Vulcan daemon is not running; start it with `vulcan daemon start --detach`, or run the sync directly without `--queue`",
        ),
        QueuedSyncError::Transport(_) => CliError::operation(format!(
            "{error}; the jobs may have been queued, so check `vulcan daemon status` before retrying"
        )),
        QueuedSyncError::Rejected(_) => CliError::operation(error),
    })?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    let aggregate = &report.aggregate;
    println!(
        "Queued {} sync job(s) for {} as {}",
        aggregate.total, aggregate.selection, aggregate.id
    );
    for child in &aggregate.children {
        println!(
            "  {}: {} ({:?})",
            child.wiki_id, child.job.job.id, child.job.job.state
        );
    }
    println!("Follow progress with `vulcan daemon status`.");
    Ok(())
}

fn handle_sync_clone(cli: &Cli, command: &SyncCommand) -> Result<(), CliError> {
    let SyncCommand::Clone {
        remote,
        path,
        id,
        profile,
        group,
        git_dir,
        platform,
        permissions_profile,
        no_device_key,
        keep_device_files,
        login,
        dry_run,
    } = command
    else {
        unreachable!("sync clone handler requires a clone command")
    };
    let id = id.as_deref().map_or_else(
        || {
            path.file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    CliError::operation("cannot derive a wiki ID from the destination; pass --id")
                })
                .and_then(|value| WikiId::parse(value).map_err(CliError::operation))
        },
        |value| WikiId::parse(value).map_err(CliError::operation),
    )?;
    let platform = resolve_sync_clone_platform(
        *platform,
        cfg!(target_os = "android"),
        std::env::var_os("PREFIX").is_some(),
    );
    let default_git_dir;
    let git_dir = if platform == GitPlatformProfile::AndroidShared && git_dir.is_none() {
        default_git_dir = vulcan_user_data_dir()
            .ok_or_else(|| CliError::operation("Vulcan user data directory is unavailable"))?
            .join("git")
            .join(format!("{}.git", id.as_str()));
        Some(default_git_dir.as_path())
    } else {
        git_dir.as_deref()
    };
    let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
    crate::commands::vault::clone_wiki(
        cli,
        &registry,
        crate::commands::vault::CloneCliRequest {
            id,
            profile: crate::commands::vault::managed_profile(*profile),
            remote,
            path,
            groups: group,
            git_dir,
            platform,
            permissions_profile: permissions_profile.as_deref(),
            no_device_key: *no_device_key,
            keep_device_files: *keep_device_files,
            login: *login,
            dry_run: *dry_run,
        },
    )
}

fn resolve_sync_clone_platform(
    explicit: Option<crate::ClonePlatformArg>,
    target_is_android: bool,
    termux_prefix_present: bool,
) -> GitPlatformProfile {
    match explicit {
        Some(crate::ClonePlatformArg::AndroidShared) => GitPlatformProfile::AndroidShared,
        None if target_is_android && termux_prefix_present => GitPlatformProfile::AndroidShared,
        None | Some(crate::ClonePlatformArg::Native) => GitPlatformProfile::native(),
    }
}

struct CliSyncProgress {
    max_attempts: usize,
    mode: CliSyncProgressMode,
    transient_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliSyncProgressMode {
    Silent,
    Transient,
    Verbose,
}

impl CliSyncProgress {
    fn new(max_attempts: usize, mode: CliSyncProgressMode) -> Self {
        Self {
            max_attempts,
            mode,
            transient_active: false,
        }
    }

    fn finish(&mut self) {
        if self.transient_active {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
            self.transient_active = false;
        }
    }
}

impl GitSyncObserver for CliSyncProgress {
    fn progress(&mut self, progress: &GitSyncProgress) -> Result<(), GitSyncObserverError> {
        match self.mode {
            CliSyncProgressMode::Silent => {}
            CliSyncProgressMode::Transient => {
                let mut stderr = io::stderr().lock();
                if progress.attempt == 0 {
                    let _ = write!(
                        stderr,
                        "\r\x1b[2KSync: {}",
                        sync_phase_message(progress.phase)
                    );
                } else {
                    let _ = write!(
                        stderr,
                        "\r\x1b[2KSync retry {}/{}: {}",
                        progress.attempt + 1,
                        self.max_attempts,
                        sync_phase_message(progress.phase)
                    );
                }
                let _ = stderr.flush();
                self.transient_active = true;
            }
            CliSyncProgressMode::Verbose => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "Sync attempt {}/{}: {}",
                    progress.attempt + 1,
                    self.max_attempts,
                    sync_phase_message(progress.phase)
                );
            }
        }
        Ok(())
    }
}

fn progress_mode(
    output: OutputFormat,
    verbosity: Verbosity,
    stderr_is_terminal: bool,
) -> CliSyncProgressMode {
    if verbosity.is_quiet() || output != OutputFormat::Human {
        CliSyncProgressMode::Silent
    } else if verbosity.is_verbose() {
        CliSyncProgressMode::Verbose
    } else if stderr_is_terminal {
        CliSyncProgressMode::Transient
    } else {
        CliSyncProgressMode::Silent
    }
}

fn sync_phase_message(phase: GitSyncPhase) -> &'static str {
    match phase {
        GitSyncPhase::Preparing => "preparing repository",
        GitSyncPhase::Capturing => "capturing local worktree",
        GitSyncPhase::Captured => "local snapshot captured",
        GitSyncPhase::BackingUp => "publishing device safety backup",
        GitSyncPhase::Fetching => "querying remote",
        GitSyncPhase::Fetched => "remote revision ready",
        GitSyncPhase::Merging => "merging revisions",
        GitSyncPhase::Pushing => "publishing with exact lease",
        GitSyncPhase::Applying => "applying accepted tree",
        GitSyncPhase::Verifying => "verifying current worktree",
        GitSyncPhase::Paused => "paused with recovery state preserved",
        GitSyncPhase::Conflicted => "conflict preserved for review",
        GitSyncPhase::Completed => "cycle complete",
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn sync_phase_messages_are_specific_and_nonempty() {
        let phases = [
            GitSyncPhase::Preparing,
            GitSyncPhase::Capturing,
            GitSyncPhase::Captured,
            GitSyncPhase::BackingUp,
            GitSyncPhase::Fetching,
            GitSyncPhase::Fetched,
            GitSyncPhase::Merging,
            GitSyncPhase::Pushing,
            GitSyncPhase::Applying,
            GitSyncPhase::Verifying,
            GitSyncPhase::Paused,
            GitSyncPhase::Conflicted,
            GitSyncPhase::Completed,
        ];
        let messages = phases.map(sync_phase_message);

        assert!(messages.iter().all(|message| !message.is_empty()));
        assert_eq!(
            messages
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            phases.len()
        );
    }

    #[test]
    fn progress_is_transient_only_for_normal_interactive_human_output() {
        assert_eq!(
            progress_mode(OutputFormat::Human, Verbosity::Normal, true),
            CliSyncProgressMode::Transient
        );
        for verbosity in [Verbosity::Verbose, Verbosity::Debug, Verbosity::Trace] {
            assert_eq!(
                progress_mode(OutputFormat::Human, verbosity, true),
                CliSyncProgressMode::Verbose
            );
        }
        for mode in [
            progress_mode(OutputFormat::Human, Verbosity::Quiet, true),
            progress_mode(OutputFormat::Human, Verbosity::Normal, false),
            progress_mode(OutputFormat::Json, Verbosity::Verbose, true),
            progress_mode(OutputFormat::Markdown, Verbosity::Verbose, true),
        ] {
            assert_eq!(mode, CliSyncProgressMode::Silent);
        }
    }

    #[test]
    fn sync_clone_selects_android_only_inside_termux() {
        assert_eq!(
            resolve_sync_clone_platform(None, true, true),
            GitPlatformProfile::AndroidShared
        );
        assert_eq!(
            resolve_sync_clone_platform(None, true, false),
            GitPlatformProfile::native()
        );
        assert_eq!(
            resolve_sync_clone_platform(None, false, true),
            GitPlatformProfile::native()
        );
        assert_eq!(
            resolve_sync_clone_platform(Some(crate::ClonePlatformArg::AndroidShared), false, false),
            GitPlatformProfile::AndroidShared
        );
        assert_eq!(
            resolve_sync_clone_platform(Some(crate::ClonePlatformArg::Native), true, true),
            GitPlatformProfile::native()
        );
    }
}

#[allow(clippy::too_many_lines)]
fn handle_non_cycle_sync_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SyncCommand,
) -> Option<Result<(), CliError>> {
    if let Some(result) = handle_termux_sync_command(cli, command) {
        return Some(result);
    }
    if let SyncCommand::Devices { command } = command {
        return Some(handle_sync_devices(cli, paths, command));
    }
    if let SyncCommand::Transport { command } = command {
        return Some(handle_sync_transport(cli, paths, command));
    }
    if let SyncCommand::Forge { command } = command {
        return Some(handle_sync_forge(cli, paths, command));
    }
    let result = match command {
        SyncCommand::Refresh {
            selection,
            wait_seconds,
        } => handle_sync_refresh(cli, paths, selection, Duration::from_secs(*wait_seconds)),
        SyncCommand::Pause { wiki, dry_run } => {
            set_automatic_sync(cli.output, paths, wiki.as_deref(), true, *dry_run)
        }
        SyncCommand::Resume { wiki, dry_run } => {
            set_automatic_sync(cli.output, paths, wiki.as_deref(), false, *dry_run)
        }
        SyncCommand::Doctor {
            wiki,
            target,
            profile,
            fix,
            dry_run,
        } => run_sync_doctor(
            cli,
            paths,
            wiki.as_deref(),
            target,
            *profile,
            fix.then_some(*dry_run),
        ),
        command @ SyncCommand::Conflicts { .. } => {
            handle_sync_conflicts_command(cli, paths, command)
        }
        SyncCommand::ConflictsArchive {
            wiki,
            older_than_days,
            include_open,
            dry_run,
        } => run_sync_conflicts_archive(
            cli,
            paths,
            wiki.as_deref(),
            *older_than_days,
            *include_open,
            *dry_run,
        ),
        SyncCommand::IgnoreDeviceFiles { wiki, dry_run } => {
            run_sync_ignore_device_files(cli, paths, wiki.as_deref(), *dry_run)
        }
        SyncCommand::Clone { .. } => {
            unreachable!("clone is dispatched before the general sync match")
        }
        SyncCommand::Run { .. } | SyncCommand::Status { .. } => return None,
        SyncCommand::Devices { .. } => {
            unreachable!("device commands are dispatched before the general sync match")
        }
        SyncCommand::TermuxInstall { .. }
        | SyncCommand::TermuxUninstall { .. }
        | SyncCommand::Schedule { .. }
        | SyncCommand::Failures { .. } => {
            unreachable!(
                "Termux and failure-log commands are dispatched before the general sync match"
            )
        }
        SyncCommand::Transport { .. } | SyncCommand::Forge { .. } => {
            unreachable!(
                "transport and forge commands are dispatched before the general sync match"
            )
        }
    };
    Some(result)
}

fn handle_termux_sync_command(cli: &Cli, command: &SyncCommand) -> Option<Result<(), CliError>> {
    match command {
        SyncCommand::Failures { wiki, job, summary } => Some(handle_sync_failures(
            cli,
            wiki.as_deref(),
            job.as_deref(),
            *summary,
        )),
        SyncCommand::Schedule { command } => Some(handle_sync_schedule(cli, command)),
        SyncCommand::TermuxInstall {
            wiki,
            period_minutes,
            network,
            charging,
            allow_low_battery,
            no_persist,
            job_id,
            network_notification_mode,
            network_failure_count,
            network_failure_minutes,
            dry_run,
        } => Some(install_termux_sync(
            cli,
            wiki,
            &TermuxSyncInstallOptions {
                period_minutes: *period_minutes,
                network: match network {
                    TermuxNetworkArg::Any => TermuxNetwork::Any,
                    TermuxNetworkArg::Unmetered => TermuxNetwork::Unmetered,
                    TermuxNetworkArg::Cellular => TermuxNetwork::Cellular,
                    TermuxNetworkArg::NotRoaming => TermuxNetwork::NotRoaming,
                },
                battery_not_low: !*allow_low_battery,
                charging: *charging,
                persisted: !*no_persist,
                job_id: *job_id,
                network_notification_mode: map_network_mode(*network_notification_mode),
                network_failure_count: *network_failure_count,
                network_failure_minutes: *network_failure_minutes,
            },
            *dry_run,
        )),
        SyncCommand::TermuxUninstall { wiki, dry_run } => {
            Some(uninstall_termux_sync(cli.output, wiki, *dry_run))
        }
        _ => None,
    }
}

fn handle_sync_schedule(cli: &Cli, command: &SyncScheduleCommand) -> Result<(), CliError> {
    let (SyncScheduleCommand::Show { wiki } | SyncScheduleCommand::Set { wiki, .. }) = command;
    WikiId::parse(wiki).map_err(CliError::operation)?;
    let state_root = vulcan_core::vulcan_user_state_dir()
        .ok_or_else(|| CliError::operation("Vulcan user state directory is unavailable"))?;
    let installed = load_termux_sync_plan(&state_root, wiki)
        .map_err(CliError::operation)?
        .ok_or_else(|| CliError::operation(format!(
            "no managed Termux sync job exists for wiki `{wiki}`; install one with `vulcan sync termux-install {wiki}`"
        )))?;
    match command {
        SyncScheduleCommand::Show { .. } => {
            if cli.output == OutputFormat::Json {
                return print_json(&installed);
            }
            println!(
                "Saved Android sync schedule for `{wiki}` (job {})",
                installed.job_id
            );
            println!("Approximate interval: {} minutes", installed.period_minutes);
            println!("Network: {:?}", installed.network);
            println!("Battery not low: {}", installed.battery_not_low);
            println!("Charging required: {}", installed.charging);
            println!("Persist across reboots: {}", installed.persisted);
            println!(
                "Network failure notices: {:?} ({} failures or {} minutes)",
                installed.network_notification_mode,
                installed.network_failure_count,
                installed.network_failure_minutes
            );
            println!("These are saved settings; inspect Android jobs with `termux-job-scheduler --pending`.");
            Ok(())
        }
        SyncScheduleCommand::Set {
            period_minutes,
            network,
            charging,
            battery_not_low,
            persisted,
            network_notification_mode,
            network_failure_count,
            network_failure_minutes,
            dry_run,
            ..
        } => {
            let update = TermuxSyncUpdate {
                period_minutes: *period_minutes,
                network: network.map(|network| match network {
                    TermuxNetworkArg::Any => TermuxNetwork::Any,
                    TermuxNetworkArg::Unmetered => TermuxNetwork::Unmetered,
                    TermuxNetworkArg::Cellular => TermuxNetwork::Cellular,
                    TermuxNetworkArg::NotRoaming => TermuxNetwork::NotRoaming,
                }),
                charging: *charging,
                battery_not_low: *battery_not_low,
                persisted: *persisted,
                network_notification_mode: network_notification_mode.map(map_network_mode),
                network_failure_count: *network_failure_count,
                network_failure_minutes: *network_failure_minutes,
            };
            install_termux_sync(cli, wiki, &update.apply_to(&installed), *dry_run)
        }
    }
}

fn install_termux_sync(
    cli: &Cli,
    wiki: &str,
    options: &TermuxSyncInstallOptions,
    dry_run: bool,
) -> Result<(), CliError> {
    let id = WikiId::parse(wiki).map_err(CliError::operation)?;
    let status = WikiRegistry::user_default()
        .map_err(CliError::operation)?
        .show(&id)
        .map_err(CliError::operation)?;
    if status.registration.sync_backend.as_deref() != Some("git")
        || status.registration.platform_profile.as_deref() != Some("android_shared")
        || status.registration.git_dir.is_none()
    {
        return Err(CliError::operation(format!(
            "wiki `{wiki}` must be a registered Git wiki with a detached git directory and the android-shared platform profile"
        )));
    }
    let paths = VaultPaths::new(status.registration.path);
    check_sync_permission(
        cli,
        &paths,
        status.registration.permissions_profile.as_deref(),
    )?;
    let state_root = vulcan_core::vulcan_user_state_dir()
        .ok_or_else(|| CliError::operation("Vulcan user state directory is unavailable"))?;
    let executable = std::env::current_exe().map_err(CliError::operation)?;
    let plan = plan_termux_sync(
        TermuxSyncAction::Install,
        wiki,
        &executable,
        &state_root,
        options,
    )
    .map_err(CliError::operation)?;
    let report = apply_termux_sync(plan, dry_run).map_err(CliError::operation)?;
    print_termux_sync_report(cli.output, &report)
}

fn uninstall_termux_sync(output: OutputFormat, wiki: &str, dry_run: bool) -> Result<(), CliError> {
    WikiId::parse(wiki).map_err(CliError::operation)?;
    let state_root = vulcan_core::vulcan_user_state_dir()
        .ok_or_else(|| CliError::operation("Vulcan user state directory is unavailable"))?;
    let executable = std::env::current_exe().map_err(CliError::operation)?;
    let installed = load_termux_sync_plan(&state_root, wiki)
        .map_err(CliError::operation)?
        .ok_or_else(|| {
            CliError::operation(format!(
                "no managed Termux synchronization job exists for wiki `{wiki}`"
            ))
        })?;
    let options = TermuxSyncInstallOptions {
        period_minutes: installed.period_minutes,
        network: installed.network,
        battery_not_low: installed.battery_not_low,
        charging: installed.charging,
        persisted: installed.persisted,
        job_id: Some(installed.job_id),
        network_notification_mode: installed.network_notification_mode,
        network_failure_count: installed.network_failure_count,
        network_failure_minutes: installed.network_failure_minutes,
    };
    let plan = plan_termux_sync(
        TermuxSyncAction::Uninstall,
        wiki,
        &executable,
        &state_root,
        &options,
    )
    .map_err(CliError::operation)?;
    let report = apply_termux_sync(plan, dry_run).map_err(CliError::operation)?;
    print_termux_sync_report(output, &report)
}

fn print_termux_sync_report(
    output: OutputFormat,
    report: &TermuxSyncReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    let action = match report.plan.action {
        TermuxSyncAction::Install => "install",
        TermuxSyncAction::Uninstall => "uninstall",
    };
    if report.dry_run {
        println!(
            "Would {action} Android job {} for wiki `{}`",
            report.plan.job_id, report.plan.wiki_id
        );
    } else {
        println!(
            "Android job {} for wiki `{}` was {action}ed",
            report.plan.job_id, report.plan.wiki_id
        );
    }
    println!("Script: {}", report.plan.script_path.display());
    if report.plan.action == TermuxSyncAction::Install {
        println!(
            "Approximate interval: {} minutes",
            report.plan.period_minutes
        );
        println!("Inspect: vulcan sync schedule show {}", report.plan.wiki_id);
        println!(
            "Change interval: vulcan sync schedule set {} --period-minutes <minutes>",
            report.plan.wiki_id
        );
    }
    Ok(())
}

fn handle_sync_conflicts_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SyncCommand,
) -> Result<(), CliError> {
    let SyncCommand::Conflicts {
        conflict_id,
        path_offset,
        path_limit,
        wiki,
    } = command
    else {
        unreachable!("conflicts handler receives a conflicts command")
    };
    run_sync_conflicts(
        cli,
        paths,
        wiki.as_deref(),
        conflict_id.as_deref(),
        *path_offset,
        *path_limit,
    )
}

fn run_sync_doctor(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    target: &crate::SyncTargetArgs,
    profile: Option<ManagedDirectoryProfileArg>,
    fix_dry_run: Option<bool>,
) -> Result<(), CliError> {
    if wiki.is_some() && profile.is_some() {
        return Err(CliError::operation(
            "`--profile` applies to direct paths only; registered wikis use their stored profile",
        ));
    }
    if let Some(paths) = external_registration(selected_paths, wiki)? {
        if fix_dry_run.is_some() {
            return Err(CliError::operation(
                "`--fix` repairs Git sync; this vault is registered with --no-sync",
            ));
        }
        let options = GitSyncOptions {
            remote: GitRemote::parse(&target.remote).map_err(CliError::operation)?,
            dry_run: true,
            ..GitSyncOptions::default()
        };
        let report =
            vulcan_app::sync::doctor_external_vault(&paths, &options, GitPlatformProfile::native());
        return print_sync_doctor_report(cli.output, &report);
    }
    let (paths, registration_profile, registration_platform) =
        resolve_sync_paths(selected_paths, wiki)?;
    let profile = if let Some(wiki) = wiki {
        let id = WikiId::parse(wiki).map_err(CliError::operation)?;
        let status = WikiRegistry::user_default()
            .map_err(CliError::operation)?
            .show(&id)
            .map_err(CliError::operation)?;
        match status.registration.profile {
            ManagedDirectoryProfile::Knowledge => SyncContentProfile::Knowledge,
            ManagedDirectoryProfile::FilesOnly => SyncContentProfile::FilesOnly,
        }
    } else if let Some(profile) = profile {
        match profile {
            ManagedDirectoryProfileArg::Knowledge => SyncContentProfile::Knowledge,
            ManagedDirectoryProfileArg::FilesOnly => SyncContentProfile::FilesOnly,
        }
    } else if let Some(registration) = crate::registered_directory_for_path(paths.vault_root())? {
        match registration.profile {
            ManagedDirectoryProfile::Knowledge => SyncContentProfile::Knowledge,
            ManagedDirectoryProfile::FilesOnly => SyncContentProfile::FilesOnly,
        }
    } else {
        SyncContentProfile::Knowledge
    };
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    let options = GitSyncOptions {
        remote: GitRemote::parse(&target.remote).map_err(CliError::operation)?,
        dry_run: true,
        ..GitSyncOptions::default()
    };
    let platform = registration_platform
        .as_deref()
        .map(GitPlatformProfile::parse)
        .transpose()
        .map_err(CliError::operation)?
        .unwrap_or_else(GitPlatformProfile::native);
    let mut report = doctor_git_vault_for_profile(
        &paths,
        &options,
        platform,
        profile,
        profile == SyncContentProfile::FilesOnly,
    );
    if let Some(dry_run) = fix_dry_run {
        vulcan_app::sync::apply_sync_doctor_fixes(&paths, &mut report, dry_run)
            .map_err(CliError::operation)?;
    }
    print_sync_doctor_report(cli.output, &report)
}

/// The vault `sync doctor` inspects when its registration says another
/// tool replicates it (`--no-sync`): the named wiki, or the registration
/// holding the selected directory.
fn external_registration(
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
) -> Result<Option<VaultPaths>, CliError> {
    let registration = if let Some(wiki) = wiki {
        let id = WikiId::parse(wiki).map_err(CliError::operation)?;
        Some(
            WikiRegistry::user_default()
                .map_err(CliError::operation)?
                .show(&id)
                .map_err(CliError::operation)?
                .registration,
        )
    } else {
        crate::registered_directory_for_path(selected_paths.vault_root())?
    };
    Ok(registration
        .filter(|registration| registration.sync_backend.as_deref() == Some("none"))
        .map(|registration| match wiki {
            Some(_) => VaultPaths::new(registration.path),
            None => selected_paths.clone(),
        }))
}

fn resolve_sync_paths(
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
) -> Result<(VaultPaths, Option<String>, Option<String>), CliError> {
    let resolved = if let Some(wiki) = wiki {
        let id = WikiId::parse(wiki).map_err(CliError::operation)?;
        let status = WikiRegistry::user_default()
            .map_err(CliError::operation)?
            .show(&id)
            .map_err(CliError::operation)?;
        if status
            .registration
            .sync_backend
            .as_deref()
            .is_some_and(|backend| backend != "git")
        {
            return Err(CliError::operation(format!(
                "wiki `{id}` uses unsupported sync backend `{}`",
                status
                    .registration
                    .sync_backend
                    .as_deref()
                    .unwrap_or_default()
            )));
        }
        (
            VaultPaths::new(status.registration.path),
            status.registration.permissions_profile,
            status.registration.platform_profile,
        )
    } else {
        (selected_paths.clone(), None, None)
    };
    Ok(resolved)
}

fn check_sync_permission(
    cli: &Cli,
    paths: &VaultPaths,
    registration_profile: Option<&str>,
) -> Result<(), CliError> {
    let profile = cli.permissions.as_deref().or(registration_profile);
    let selection = resolve_permission_profile(paths, profile).map_err(CliError::operation)?;
    ProfilePermissionGuard::new(paths, selection)
        .check_git()
        .map_err(CliError::operation)
}

fn handle_sync_devices(
    cli: &Cli,
    selected_paths: &VaultPaths,
    command: &SyncDeviceCommand,
) -> Result<(), CliError> {
    if let SyncDeviceCommand::SetName {
        device_id,
        name,
        wiki,
        dry_run,
    } = command
    {
        return handle_sync_device_name(
            cli,
            selected_paths,
            wiki.as_deref(),
            device_id,
            Some(name),
            *dry_run,
        );
    }
    if let SyncDeviceCommand::ClearName {
        device_id,
        wiki,
        dry_run,
    } = command
    {
        return handle_sync_device_name(
            cli,
            selected_paths,
            wiki.as_deref(),
            device_id,
            None,
            *dry_run,
        );
    }
    let (wiki, target) = match command {
        SyncDeviceCommand::List { wiki, target, .. }
        | SyncDeviceCommand::Register { wiki, target, .. }
        | SyncDeviceCommand::Revoke { wiki, target, .. }
        | SyncDeviceCommand::Unregister { wiki, target, .. }
        | SyncDeviceCommand::Fetch { wiki, target, .. }
        | SyncDeviceCommand::Remove { wiki, target, .. } => (wiki.as_deref(), target),
        SyncDeviceCommand::SetName { .. } | SyncDeviceCommand::ClearName { .. } => unreachable!(),
    };
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    let options =
        SyncDeviceOptions::new(GitRemote::parse(&target.remote).map_err(CliError::operation)?);
    match command {
        SyncDeviceCommand::List { offline, .. } => {
            let report = list_sync_device_backups_with_observation(&paths, &options, !offline)
                .map_err(CliError::operation)?;
            print_sync_device_list(cli.output, &report)
        }
        SyncDeviceCommand::Register {
            public_key,
            label,
            dry_run,
            ..
        } => {
            let text = read_public_key_input(public_key)?;
            let report =
                register_placeholder(&paths, &options.remote, &text, label.as_deref(), *dry_run)
                    .map_err(CliError::operation)?;
            print_registration_change(cli.output, &report)
        }
        SyncDeviceCommand::Revoke {
            device_id, dry_run, ..
        } => {
            let report = revoke_registration(&paths, &options.remote, device_id, *dry_run)
                .map_err(CliError::operation)?;
            print_registration_change(cli.output, &report)
        }
        SyncDeviceCommand::Unregister {
            device_id, dry_run, ..
        } => {
            let report = unregister_registration(&paths, &options.remote, device_id, *dry_run)
                .map_err(CliError::operation)?;
            print_registration_change(cli.output, &report)
        }
        SyncDeviceCommand::Fetch {
            device_id, dry_run, ..
        } => {
            let report = fetch_sync_device_backup(&paths, &options, device_id, *dry_run)
                .map_err(CliError::operation)?;
            print_sync_device_fetch(cli.output, &report)
        }
        SyncDeviceCommand::Remove {
            device_id, dry_run, ..
        } => {
            let report = remove_sync_device_backup(&paths, &options, device_id, *dry_run)
                .map_err(CliError::operation)?;
            print_sync_device_remove(cli.output, &report)
        }
        SyncDeviceCommand::SetName { .. } | SyncDeviceCommand::ClearName { .. } => unreachable!(),
    }
}

fn handle_sync_device_name(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    device_id: &str,
    name: Option<&str>,
    dry_run: bool,
) -> Result<(), CliError> {
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    set_sync_device_name(&paths, device_id, name, dry_run).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "device_id": device_id,
            "name": name,
            "dry_run": dry_run,
        }));
    }
    let action = match (name, dry_run) {
        (Some(_), true) => "Would set",
        (Some(_), false) => "Set",
        (None, true) => "Would clear",
        (None, false) => "Cleared",
    };
    match name {
        Some(name) => println!("{action} device name {name} for {device_id}."),
        None => println!("{action} device name for {device_id}."),
    }
    Ok(())
}

fn print_sync_device_list(
    output: OutputFormat,
    report: &SyncDeviceListReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    println!(
        "Device inventory (remote {}, profile {})",
        report.remote, report.profile
    );
    match report.remote_observation.state {
        SyncDeviceRemoteObservationState::Available => {
            println!("Remote device safety backups observed: {}", report.count);
            println!("Remote observation: available now.");
        }
        SyncDeviceRemoteObservationState::Unavailable => {
            println!("Remote device safety backups: unknown");
            println!("Remote observation: unavailable; showing local inventory only.");
            if let Some(error) = &report.remote_observation.error {
                println!("  Error: {error}");
            }
        }
        SyncDeviceRemoteObservationState::NotRequested => {
            println!("Remote device safety backups: not requested (--offline); unknown.");
            println!("Remote observation: not requested; showing local inventory only.");
        }
    }
    if let Some(device_id) = &report.current_device_id {
        println!("This device: {device_id}");
    }
    if report.backups.is_empty() {
        if report.remote_observation.state == SyncDeviceRemoteObservationState::Available {
            println!("No device backups found. A successful non-dry-run sync creates one.");
        } else if report.remote_observation.state == SyncDeviceRemoteObservationState::NotRequested
        {
            println!("No remote backups were requested; remote backup state is unknown.");
        } else {
            println!("No remote backups were observed; remote backup state is unknown.");
        }
    } else {
        for backup in &report.backups {
            println!(
                "\n{}{}",
                backup.name.as_deref().unwrap_or("(unnamed)"),
                if backup.current_device {
                    " (this device)"
                } else {
                    ""
                }
            );
            println!("  ID: {}", backup.device_id);
            println!("  ID kind: {}", device_id_kind_label(backup.identity_kind));
            println!(
                "  Remote backup: {} at {}",
                backup.revision, backup.remote_ref
            );
            match backup.recovery_status {
                SyncDeviceRecoveryStatus::NotFetched => {
                    println!("  Local recovery: not fetched");
                }
                SyncDeviceRecoveryStatus::Current => {
                    println!("  Local recovery: current at {}", backup.recovery_ref);
                }
                SyncDeviceRecoveryStatus::Stale => {
                    println!(
                        "  Local recovery: stale at {} in {}",
                        backup.recovery_revision.as_deref().unwrap_or("unknown"),
                        backup.recovery_ref
                    );
                }
            }
        }
    }
    print_sync_device_local_inventory(report);
    if !report.backups.is_empty() {
        println!("\nRecover another device with: vulcan sync devices fetch <device-id>");
    }
    if let Some(registrations) = &report.registrations {
        print_registrations(registrations);
    } else if let Some(error) = &report.registrations_error {
        println!("\nRegistrations unavailable: {error}");
    }
    Ok(())
}

fn print_sync_device_local_inventory(report: &SyncDeviceListReport) {
    if !report.retained_recovery.is_empty() {
        if report.remote_observation.state == SyncDeviceRemoteObservationState::Available {
            println!("\nRetained local recovery copies without a remote backup:");
        } else if report.remote_observation.state == SyncDeviceRemoteObservationState::NotRequested
        {
            println!("\nRetained local recovery copies (remote backup not requested):");
        } else {
            println!("\nRetained local recovery copies (remote backup status unknown):");
        }
        for recovery in &report.retained_recovery {
            println!(
                "\n{}{}",
                recovery.name.as_deref().unwrap_or("(unnamed)"),
                if recovery.current_device {
                    " (this device)"
                } else {
                    ""
                }
            );
            println!("  ID: {}", recovery.device_id);
            println!(
                "  ID kind: {}",
                device_id_kind_label(recovery.identity_kind)
            );
            println!(
                "  Local recovery: {} at {}",
                recovery.revision, recovery.recovery_ref
            );
        }
    }
    let named_without_recovery =
        if report.remote_observation.state == SyncDeviceRemoteObservationState::NotRequested {
            &report.named_without_local_recovery
        } else {
            &report.named_without_backup
        };
    if !named_without_recovery.is_empty() {
        if report.remote_observation.state == SyncDeviceRemoteObservationState::Available {
            println!("\nNamed devices without a backup or local recovery copy:");
        } else if report.remote_observation.state == SyncDeviceRemoteObservationState::NotRequested
        {
            println!(
                "\nNamed devices without a local recovery copy (remote backup not requested):"
            );
        } else {
            println!(
                "\nNamed devices without a local recovery copy (remote backup status unknown):"
            );
        }
        for device in named_without_recovery {
            println!(
                "\n{}{}\n  ID: {}",
                device.name,
                if device.current_device {
                    " (this device)"
                } else {
                    ""
                },
                device.device_id
            );
            println!("  ID kind: {}", device_id_kind_label(device.identity_kind));
        }
    }
}

fn device_id_kind_label(kind: GitSyncDeviceIdKind) -> &'static str {
    match kind {
        GitSyncDeviceIdKind::SshKeyV1 => "ssh_key_v1 (key-shaped ID; unverified)",
    }
}

fn print_sync_device_fetch(
    output: OutputFormat,
    report: &SyncDeviceFetchReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.dry_run {
        println!(
            "Would fetch device {} at {} into {}.",
            report.device_id, report.revision, report.local_device_ref
        );
        if let Some(local_live) = &report.local_live_ref {
            println!("Would also fetch accepted live into {local_live} for comparison.");
        }
        return Ok(());
    }
    println!(
        "Fetched device {} at {} into durable local ref {}.",
        report.device_id, report.revision, report.local_device_ref
    );
    if let Some(relation) = report.relation {
        println!(
            "Relationship to accepted live: {}.",
            device_relation_label(relation)
        );
    }
    let changed_paths = report.changed_paths.as_deref().unwrap_or_default();
    if changed_paths.is_empty() {
        println!("Changed paths versus accepted live: none.");
    } else {
        println!(
            "Changed paths versus accepted live ({}): {}",
            changed_paths.len(),
            changed_paths.join(", ")
        );
    }
    if let Some(local_live) = &report.local_live_ref {
        println!(
            "Review: git diff {}..{}",
            local_live, report.local_device_ref
        );
    }
    println!(
        "Isolate for conflict resolution: git worktree add --detach <new-directory> {}",
        report.local_device_ref
    );
    Ok(())
}

fn print_sync_device_remove(
    output: OutputFormat,
    report: &SyncDeviceRemoveReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.dry_run {
        println!(
            "Safe to prune integrated remote safety backup {} at {} ({}).",
            report.device_id,
            report.revision,
            device_relation_label(report.relation)
        );
        println!(
            "Run again without --dry-run to delete remote ref {}; device, Git, and vault access will remain unchanged.",
            report.remote_device_ref
        );
    } else if report.removed {
        println!(
            "Pruned remote safety backup {}. Local recovery ref {} remains available. Device, Git, and vault access are unchanged.",
            report.remote_device_ref, report.local_recovery_retained
        );
    } else {
        println!("Remote safety backup was already absent; local recovery ref remains available. Device, Git, and vault access are unchanged.");
    }
    Ok(())
}

const fn device_relation_label(relation: SyncDeviceRelation) -> &'static str {
    match relation {
        SyncDeviceRelation::LiveUninitialized => "accepted live is uninitialized",
        SyncDeviceRelation::Same => "identical to accepted live",
        SyncDeviceRelation::Integrated => "fully integrated into accepted live",
        SyncDeviceRelation::ContainsLive => "contains accepted live plus device-only commits",
        SyncDeviceRelation::Diverged => "diverged and contains device-only history",
    }
}

fn run_sync_conflicts_archive(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    older_than_days: u64,
    include_open: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    let older_than = std::time::Duration::from_secs(older_than_days.saturating_mul(24 * 60 * 60));
    let report = vulcan_app::sync_conflicts::archive_sync_conflicts(
        &paths,
        older_than,
        include_open,
        dry_run,
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    let verb = if dry_run { "Would archive" } else { "Archived" };
    println!(
        "{verb} {} conflict(s); the archive holds {}.",
        report.archived.len(),
        report.archived_total
    );
    for id in &report.archived {
        println!("  {id}");
    }
    if report.remote_refs_released > 0 {
        println!(
            "Deleted {} remote conflict ref(s) of the archived conflicts.",
            report.remote_refs_released
        );
    }
    Ok(())
}

fn run_sync_ignore_device_files(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    dry_run: bool,
) -> Result<(), CliError> {
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    let report = vulcan_app::sync_device_files::ignore_device_files(&paths, dry_run)
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    for file in &report.already_ignored {
        println!("Already ignored: {file}");
    }
    if report.added.is_empty() && report.untracked.is_empty() {
        println!("Per-device files are already ignored and untracked; nothing to change.");
        return Ok(());
    }
    if !report.added.is_empty() {
        let verb = if dry_run { "Would add" } else { "Added" };
        println!("{verb} to {}:", report.gitignore);
        for entry in &report.added {
            println!("  {entry}");
        }
    }
    if !report.untracked.is_empty() {
        let verb = if dry_run { "Would remove" } else { "Removed" };
        println!("{verb} from the index (this device keeps its copy):");
        for file in &report.untracked {
            println!("  {file}");
        }
    }
    println!(
        "Commit the change to stop sharing these files; devices that pull it lose their copy, which Obsidian recreates."
    );
    Ok(())
}

fn run_sync_conflicts(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    conflict_id: Option<&str>,
    path_offset: usize,
    path_limit: Option<usize>,
) -> Result<(), CliError> {
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    if conflict_id.is_none() && (path_offset != 0 || path_limit.is_some()) {
        return Err(CliError::operation(
            "--path-offset and --path-limit require a conflict ID",
        ));
    }
    if let Some(conflict_id) = conflict_id {
        let report = if let Some(limit) = path_limit {
            vulcan_app::sync_conflicts::get_sync_conflict_page(
                &paths,
                conflict_id,
                path_offset,
                limit,
            )
        } else {
            get_sync_conflict(&paths, conflict_id)
        }
        .map_err(CliError::operation)?;
        print_sync_conflict_detail(cli.output, &report)
    } else {
        let report = list_sync_conflicts(&paths).map_err(CliError::operation)?;
        print_sync_conflict_list(cli.output, &report, wiki)
    }
}

fn print_sync_conflict_list(
    output: OutputFormat,
    report: &SyncConflictListReport,
    wiki: Option<&str>,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    println!("Retained unresolved sync conflicts: {}", report.count);
    if report.superseded_count > 0 {
        println!(
            "Superseded conflict records retained as history: {}",
            report.superseded_count
        );
    }
    if report.archived_count > 0 {
        println!(
            "Archived closed conflicts (readable by ID): {}",
            report.archived_count
        );
    }
    for conflict in &report.conflicts {
        println!(
            "{}\t{:?}\t{} path(s), {} pending group(s)\t{}",
            conflict.id,
            conflict.scope,
            conflict.path_count,
            conflict.pending_group_count,
            if conflict.paths_complete {
                conflict.paths.join(", ")
            } else {
                format!(
                    "{} … ({} of {})",
                    conflict.paths.join(", "),
                    conflict.paths_returned,
                    conflict.path_count
                )
            }
        );
        println!(
            "  Inspect: vulcan sync conflicts {}{}",
            conflict.id,
            sync_wiki_selector(wiki)
        );
    }
    if report.count > 0 {
        println!("Conflict records are retained from the removed whole-worktree sync mode and can no longer be resolved; the preserved sides stay readable here and under refs/vulcan/conflicts. Once you have kept what you need, `vulcan sync conflicts-archive --include-open` archives them.");
    } else {
        println!("No conflict records are retained.");
    }
    Ok(())
}

fn print_sync_conflict_detail(
    output: OutputFormat,
    report: &SyncConflictDetailReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    println!("Conflict {} ({:?})", report.record.id, report.resolution);
    println!("Scope:  {:?}", report.record.scope);
    println!("Local:  {}", report.record.local_revision);
    println!("Remote: {}", report.record.remote_revision);
    if let Some(base) = &report.record.base_revision {
        println!("Base:   {base}");
    }
    println!(
        "Progress: {} pending, {} prepared, {} published, {} applied, {} need rebase ({} total groups)",
        report.progress.pending_groups,
        report.progress.prepared_groups,
        report.progress.published_groups,
        report.progress.applied_groups,
        report.progress.needs_rebase_groups,
        report.progress.total_groups,
    );
    for path in &report.record.paths {
        if let Some(classification) = &path.classification {
            println!(
                "Path:   {} [group {} {:?}] ({:?}; {:?})",
                path.path,
                path.group_id,
                path.group_kind,
                classification.class,
                classification.effective_resolution
            );
        } else {
            println!(
                "Path:   {} [group {} {:?}]",
                path.path, path.group_id, path.group_kind
            );
        }
    }
    if let Some(page) = &report.path_page {
        println!(
            "Path page: offset {}, returned {}, total {}{}",
            page.offset,
            report.record.paths.len(),
            page.total,
            page.next_offset
                .map_or_else(String::new, |offset| format!(", next offset {offset}"))
        );
    }
    if let Some(original) = &report.record.carried_from {
        println!(
            "Carried forward from conflict {original}: its files changed again on the live branch; this record compares your version with what is live now."
        );
    }
    if report.resolution == SyncConflictResolutionState::Superseded {
        println!("Action: none; later synchronization superseded this immutable history record.");
        if let Some(supersession) = &report.supersession {
            println!("Current revision: {}", supersession.current_revision);
            if let Some(replacement) = &supersession.replacement_conflict_id {
                println!("Replacement conflict: {replacement}");
            }
        }
        return Ok(());
    }
    println!("Conflict records are retained from the removed whole-worktree sync mode and can no longer be resolved; the preserved sides stay readable here and under refs/vulcan/conflicts. Once you have kept what you need, `vulcan sync conflicts-archive --include-open` archives them.");
    Ok(())
}

fn sync_wiki_selector(wiki: Option<&str>) -> String {
    wiki.map_or_else(String::new, |wiki| format!(" --wiki {wiki}"))
}

fn print_sync_doctor_report(
    output: OutputFormat,
    report: &SyncDoctorReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    println!(
        "Sync doctor: {} ({})",
        report.vault.display(),
        if report.healthy {
            "no errors"
        } else {
            "errors found"
        }
    );
    for check in &report.checks {
        let severity = match check.severity {
            SyncDoctorSeverity::Pass => "pass",
            SyncDoctorSeverity::Info => "info",
            SyncDoctorSeverity::Warning => "warning",
            SyncDoctorSeverity::Error => "error",
        };
        println!("{severity}\t{}\t{}", check.code, check.message);
    }
    for fix in &report.fixes {
        let label = if fix.dry_run { "would fix" } else { "fixed" };
        println!("{label}\t{}\t{}", fix.code, fix.message);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct AutomaticSyncReport {
    action: &'static str,
    dry_run: bool,
    wiki: WikiRegistration,
}

fn set_automatic_sync(
    output: OutputFormat,
    paths: &VaultPaths,
    wiki: Option<&str>,
    paused: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
    let id = match wiki {
        Some(wiki) => WikiId::parse(wiki).map_err(CliError::operation)?,
        None => {
            registry
                .find_by_path(paths.vault_root())
                .map_err(CliError::operation)?
                .id
        }
    };
    let wiki = registry
        .update(
            &id,
            &UpdateWikiRequest {
                sync_backend: None,
                groups_to_add: Vec::new(),
                groups_to_remove: Vec::new(),
                permissions_profile: None,
                sync_paused: Some(paused),
                profile: None,
                execution_trust: None,
                mcp_remote: None,
            },
            dry_run,
        )
        .map_err(CliError::operation)?;
    let report = AutomaticSyncReport {
        action: if paused { "pause" } else { "resume" },
        dry_run,
        wiki,
    };
    if output == OutputFormat::Json {
        print_json(&report)
    } else {
        println!(
            "Automatic sync {} for wiki `{}`{}.",
            if paused { "paused" } else { "resumed" },
            report.wiki.id,
            if dry_run { " (dry run)" } else { "" }
        );
        Ok(())
    }
}

fn registered_selection(
    selection: &SyncSelectionArgs,
) -> Result<Option<RegisteredSyncSelection>, CliError> {
    if selection.all {
        Ok(Some(RegisteredSyncSelection::All))
    } else if let Some(group) = &selection.group {
        WikiId::parse(group).map_err(CliError::operation)?;
        Ok(Some(RegisteredSyncSelection::Group(group.clone())))
    } else {
        selection
            .wiki
            .as_deref()
            .map(WikiId::parse)
            .transpose()
            .map(|id| id.map(RegisteredSyncSelection::Wiki))
            .map_err(CliError::operation)
    }
}

fn print_registered_sync_report(
    output: OutputFormat,
    report: &RegisteredSyncReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.dry_run {
        println!(
            "Registered sync preview {}: {} clear, {} with unresolved conflicts, {} incomplete, {} inspection failures (no changes applied)",
            report.selection,
            report.succeeded,
            report.conflicted,
            report.incomplete,
            report.failed
        );
    } else {
        println!(
            "Registered sync {}: {} succeeded, {} conflicted, {} incomplete, {} failed",
            report.selection, report.succeeded, report.conflicted, report.incomplete, report.failed
        );
    }
    if report.external > 0 {
        println!(
            "{} registered with --no-sync: replicated outside Vulcan (external)",
            report.external
        );
    }
    for item in &report.items {
        if let Some(sync) = &item.report {
            let outcome = if sync.sync.dry_run {
                sync_preview_message(&sync.sync)
            } else {
                format!("{:?}", sync.sync.outcome)
            };
            let retained = item.retained_conflicts.map_or_else(String::new, |count| {
                if count == 0 {
                    String::new()
                } else {
                    format!(
                        "; {count} active unresolved conflict(s) (inspect resolution choices with `vulcan sync conflicts --wiki {}`)",
                        item.wiki_id
                    )
                }
            });
            let incomplete = item
                .retained_conflicts_error
                .as_deref()
                .map_or_else(String::new, |error| {
                    format!("; retained conflict status unavailable: {error}")
                });
            let backup = sync
                .sync
                .device_backup
                .as_ref()
                .map_or_else(String::new, |backup| {
                    format!(
                        "; device backup {} at {}",
                        device_backup_outcome_label(backup.outcome),
                        backup.reference
                    )
                });
            println!(
                "{}\t{}{}{}{}\t{}",
                item.wiki_id,
                outcome,
                retained,
                incomplete,
                backup,
                item.path.display()
            );
            if let Some(warning) =
                vulcan_app::sync::device_backup_warning(sync.sync.device_backup.as_ref())
            {
                eprintln!("warning: {}: {warning}", item.wiki_id);
            }
            if let Some(branch) = sync.sync.branch.as_ref() {
                for mirror in &branch.mirrors {
                    if let Some((_, detail)) = mirror.problem() {
                        eprintln!(
                            "warning: {}: mirror {} was not updated: {}",
                            item.wiki_id,
                            mirror.remote,
                            detail.unwrap_or("no detail")
                        );
                    }
                }
            }
            if let Some(hint) = device_files_hint(&sync.device_files, Some(item.wiki_id.as_str())) {
                eprintln!("hint: {}: {hint}", item.wiki_id);
            }
        } else if let Some(detail) = &item.external {
            println!(
                "{}\texternal\t{}: {detail}",
                item.wiki_id,
                item.path.display()
            );
        } else if let Some(error) = &item.error {
            println!("{}\terror\t{}: {error}", item.wiki_id, item.path.display());
        }
    }
    Ok(())
}

fn print_sync_report(
    output: OutputFormat,
    verbosity: Verbosity,
    report: &VaultSyncReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let outcome = if report.sync.dry_run {
                format!(
                    "Sync preview: {} (no changes applied)",
                    sync_preview_message(&report.sync)
                )
            } else {
                sync_outcome_message(report.sync.outcome, report.sync.remote.as_str())
            };
            println!("{outcome}");
            if let Some(branch) = &report.sync.branch {
                if let Some(line) = branch_lane_message(branch) {
                    println!("{line}");
                }
                if let Some(line) = branch_push_message(branch) {
                    println!("{line}");
                }
                for line in mirror_messages(branch) {
                    println!("{line}");
                }
            }
            print_device_lines(verbosity, report);
            if verbosity.is_verbose() {
                print_sync_operational_stats(&report.operational_stats);
            }
            if let Some(pause) = &report.sync.pause {
                let detail = sync_pause_message(pause);
                println!("Paused: {detail}. Captured work remains reachable.");
            }
            if let Some(refresh) = &report.cache_refresh {
                println!(
                    "Cache refreshed: {} added, {} updated, {} deleted",
                    refresh.added, refresh.updated, refresh.deleted
                );
            }
            if let Some(error) = &report.cache_refresh_error {
                println!(
                    "Warning: the vault synchronized, but refreshing the rebuildable cache failed: {error}"
                );
            }
            if let Some(recovered) = &report.state.recovered_from {
                println!(
                    "Recovery: recaptured after interrupted transaction {} in {:?} state.",
                    recovered.transaction_id, recovered.phase
                );
            }
            if let Some(retained) = &report.state.retained {
                println!(
                    "Retained state: transaction {} is {:?} at {}.",
                    retained.transaction_id,
                    retained.phase,
                    report.state.journal_path.display()
                );
            }
            Ok(())
        }
    }
}

fn sync_pause_message(pause: &vulcan_app::sync::GitSyncPause) -> String {
    match pause.reason {
        vulcan_app::sync::GitSyncPauseReason::HeadMoved => format!(
            "HEAD moved from {} to {}",
            pause
                .expected_head
                .as_ref()
                .map_or("unborn", |oid| oid.as_str()),
            pause
                .actual_head
                .as_ref()
                .map_or("unborn", |oid| oid.as_str())
        ),
        vulcan_app::sync::GitSyncPauseReason::OperationInProgress => format!(
            "Git {} operation is in progress",
            pause.operation.as_deref().unwrap_or("unknown")
        ),
        vulcan_app::sync::GitSyncPauseReason::BranchPaused => format!(
            "branch lane paused: {}",
            pause.detail.as_deref().unwrap_or("unknown reason")
        ),
    }
}

fn print_sync_operational_stats(stats: &vulcan_app::sync::SyncOperationalStats) {
    println!(
        "Operational stats: {} Git subprocesses; {} ms total (backend {}, cache {}).",
        stats
            .git_subprocesses
            .map_or_else(|| "unavailable".to_string(), |count| count.to_string()),
        stats.elapsed_ms,
        stats.backend_cycle_ms,
        stats.cache_refresh_ms,
    );
}

fn sync_outcome_message(outcome: GitSyncOutcome, remote: &str) -> String {
    match outcome {
        GitSyncOutcome::Planned => {
            format!("Sync preview: inspected {remote} (no changes applied)")
        }
        GitSyncOutcome::Paused => format!("Sync: paused before reconciling with {remote}"),
        GitSyncOutcome::UpToDate => format!("Sync: up to date with {remote}"),
        GitSyncOutcome::Pushed => format!("Sync: pushed to {remote}"),
        GitSyncOutcome::Pulled => format!("Sync: pulled from {remote}"),
    }
}

fn sync_preview_message(report: &GitSyncReport) -> String {
    branch_preview_message(report.branch.as_ref())
}

fn branch_preview_message(branch: Option<&GitBranchSync>) -> String {
    branch.map_or_else(
        || "branch not inspected".to_string(),
        |branch| {
            let name = branch
                .branch
                .as_str()
                .strip_prefix("refs/heads/")
                .unwrap_or(branch.branch.as_str());
            match branch.action {
                GitBranchSyncAction::UpToDate => format!("branch {name} is up to date"),
                GitBranchSyncAction::Planned => format!(
                    "branch {name}: {}",
                    branch
                        .detail
                        .as_deref()
                        .unwrap_or("changes would be required")
                ),
                GitBranchSyncAction::Skipped => format!("branch {name} was skipped"),
                action => format!("branch {name} preview: {action:?}"),
            }
        },
    )
}

/// The device backup line, the device ID for previews and verbose runs, a
/// warning when this device's backup had to be bridged, and a hint while
/// per-device Obsidian files are still shared.
fn print_device_lines(verbosity: Verbosity, report: &VaultSyncReport) {
    let sync = &report.sync;
    if let Some(backup) = &sync.device_backup {
        println!(
            "Device backup: snapshot {} is reachable from {} at {} ({}).",
            backup.snapshot_revision,
            sync.remote,
            backup.reference,
            device_backup_outcome_label(backup.outcome)
        );
    }
    if sync.dry_run || verbosity.is_verbose() {
        println!("Device: {}", sync.device_id.as_str());
    }
    if let Some(warning) = vulcan_app::sync::device_backup_warning(sync.device_backup.as_ref()) {
        eprintln!("warning: {warning}");
    }
    if let Some(hint) = device_files_hint(&report.device_files, None) {
        eprintln!("hint: {hint}");
    }
}

/// Names the per-device files a sync still shares and the command that
/// stops it. Sync itself never edits `.gitignore`.
fn device_files_hint(files: &[String], wiki: Option<&str>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let target = wiki.map_or_else(String::new, |wiki| format!(" {wiki}"));
    Some(format!(
        "{} {} per-device and synced; run `vulcan sync doctor{target} --fix` so each device keeps its own copy",
        files.join(", "),
        if files.len() == 1 { "is" } else { "are" }
    ))
}

const fn device_backup_outcome_label(outcome: GitDeviceBackupOutcome) -> &'static str {
    match outcome {
        GitDeviceBackupOutcome::Current => "already protected",
        GitDeviceBackupOutcome::Published => "published",
        GitDeviceBackupOutcome::Bridged => "published with prior device history preserved",
    }
}

/// Renders the branch lane for human output. Steady states (up to date,
/// skipped for lack of upstream) stay quiet; everything else gets one line.
fn branch_lane_message(branch: &GitBranchSync) -> Option<String> {
    let name = branch
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.branch.as_str());
    let revision = branch.after.as_ref().map(ToString::to_string);
    match branch.action {
        GitBranchSyncAction::UpToDate | GitBranchSyncAction::Skipped => None,
        GitBranchSyncAction::FastForwarded => Some(format!(
            "Branch {name} fast-forwarded to {}.",
            revision.as_deref().unwrap_or("unknown"),
        )),
        GitBranchSyncAction::Merged => Some(format!(
            "Branch {name} merged at {}.",
            revision.as_deref().unwrap_or("unknown"),
        )),
        GitBranchSyncAction::Rebased => Some(format!(
            "Branch {name} rebased at {}.",
            revision.as_deref().unwrap_or("unknown"),
        )),
        GitBranchSyncAction::Adopted => Some(format!(
            "Branch {name} adopted {} already synchronized through live.",
            revision.as_deref().unwrap_or("unknown"),
        )),
        GitBranchSyncAction::Paused => Some(format!(
            "Branch {name} paused: {}.",
            branch.detail.as_deref().unwrap_or("unknown reason"),
        )),
        GitBranchSyncAction::Deferred => Some(format!(
            "Branch {name} deferred: {}.",
            branch.detail.as_deref().unwrap_or("unknown reason"),
        )),
        GitBranchSyncAction::Failed => Some(format!(
            "Branch {name} failed: {}.",
            branch.detail.as_deref().unwrap_or("unknown reason"),
        )),
        GitBranchSyncAction::Planned => Some(format!(
            "Branch {name} would pull: {}.",
            branch.detail.as_deref().unwrap_or("unknown plan"),
        )),
    }
}

/// One line per mirror part (the branch, the device backup, the tags) that
/// moved or failed; parts already current stay quiet.
fn mirror_messages(branch: &GitBranchSync) -> Vec<String> {
    use vulcan_app::sync::GitMirrorOutcome;
    let name = branch
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.branch.as_str());
    let mut messages = Vec::new();
    for mirror in &branch.mirrors {
        let remote = &mirror.remote;
        let not_updated = |detail: Option<&str>| {
            format!(
                "Mirror {remote} was not updated: {}.",
                detail.unwrap_or("no detail")
            )
        };
        messages.extend(match mirror.outcome {
            GitMirrorOutcome::UpToDate => None,
            GitMirrorOutcome::Pushed => Some(format!("Mirrored branch {name} to {remote}.")),
            GitMirrorOutcome::Planned => Some(format!("Would mirror branch {name} to {remote}.")),
            _ => Some(not_updated(mirror.detail.as_deref())),
        });
        if let Some(backup) = &mirror.device_backup {
            messages.extend(match backup.outcome {
                GitMirrorOutcome::UpToDate => None,
                GitMirrorOutcome::Pushed => {
                    Some(format!("Mirrored the device backup to {remote}."))
                }
                GitMirrorOutcome::Planned => {
                    Some(format!("Would mirror the device backup to {remote}."))
                }
                _ => Some(not_updated(backup.detail.as_deref())),
            });
        }
        if let Some(tags) = &mirror.tags {
            let count = |count: usize| {
                if count == 1 {
                    "1 tag".to_string()
                } else {
                    format!("{count} tags")
                }
            };
            if !tags.pushed.is_empty() {
                messages.push(if tags.outcome == GitMirrorOutcome::Planned {
                    format!("Would mirror {} to {remote}.", count(tags.pushed.len()))
                } else {
                    format!("Mirrored {} to {remote}.", count(tags.pushed.len()))
                });
            }
            if matches!(
                tags.outcome,
                GitMirrorOutcome::Failed | GitMirrorOutcome::Rejected
            ) {
                messages.push(not_updated(tags.detail.as_deref()));
            }
        }
    }
    messages
}

/// Renders a branch publication success or failure. A lane that did not need
/// publication stays quiet.
fn branch_push_message(branch: &GitBranchSync) -> Option<String> {
    let name = branch
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.branch.as_str());
    if branch.pushed {
        Some(format!(
            "Pushed branch {name} to {}.",
            branch.remote.as_ref().map_or("unknown", GitRemote::as_str),
        ))
    } else {
        branch
            .push_detail
            .as_deref()
            .map(|detail| format!("Branch {name} was not pushed: {detail}."))
    }
}

#[cfg(test)]
mod sync_report_tests {
    use super::*;
    use vulcan_app::sync::GitRefName;

    #[test]
    fn refresh_lines_explain_pauses_and_running_syncs() {
        use vulcan_app::sync::SyncJobState;
        let entry = |outcome, state, detail: Option<&str>| SyncRefreshEntry {
            wiki_id: "grimoire".to_string(),
            outcome,
            job_id: None,
            state,
            detail: detail.map(str::to_string),
        };
        let paused = sync_refresh_line(&entry(
            WikiActivityOutcome::Fresh,
            Some(SyncJobState::Paused),
            Some("branch lane paused: branch diverged"),
        ));
        assert!(paused.contains("branch diverged"), "{paused}");
        assert!(paused.contains("git pull --rebase && git push"), "{paused}");
        assert_eq!(
            sync_refresh_line(&entry(
                WikiActivityOutcome::Queued,
                Some(SyncJobState::Succeeded),
                None
            )),
            "grimoire: up to date"
        );
        assert!(sync_refresh_line(&entry(
            WikiActivityOutcome::Pending,
            Some(SyncJobState::Running),
            None
        ))
        .contains("still running"));
        assert!(
            sync_refresh_line(&entry(WikiActivityOutcome::Paused, None, None))
                .contains("vulcan sync resume grimoire")
        );
    }

    #[test]
    fn missing_public_key_file_error_names_the_path_and_explains_the_argument() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFiTCRfFzqLV";
        let error = read_public_key_input(std::path::Path::new(key)).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(key), "{message}");
        assert!(message.contains("takes the path of a file"), "{message}");
        assert!(message.contains("`-` for stdin"), "{message}");
    }

    #[test]
    fn public_key_read_hint_is_limited_to_missing_files() {
        let error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let message = public_key_read_message("key.pub", &error);
        assert!(message.starts_with("failed to read public key from key.pub: "));
        assert!(!message.contains("takes the path"), "{message}");
    }

    #[test]
    fn sync_outcome_messages_are_compact_and_human_readable() {
        assert_eq!(
            sync_outcome_message(GitSyncOutcome::Planned, "origin"),
            "Sync preview: inspected origin (no changes applied)"
        );
        assert_eq!(
            sync_outcome_message(GitSyncOutcome::UpToDate, "origin"),
            "Sync: up to date with origin"
        );
        assert_eq!(
            sync_outcome_message(GitSyncOutcome::Pushed, "backup"),
            "Sync: pushed to backup"
        );
    }

    fn branch_lane(action: GitBranchSyncAction, detail: Option<&str>) -> GitBranchSync {
        GitBranchSync {
            branch: GitRefName::parse("refs/heads/main").expect("branch"),
            remote: Some(GitRemote::parse("origin").expect("remote")),
            upstream: None,
            tracking: None,
            before: None,
            after: None,
            action,
            pause: None,
            detail: detail.map(str::to_string),
            pushed: false,
            push_detail: None,
            push_outcome: None,
            mirror_config: Vec::new(),
            mirrors: Vec::new(),
        }
    }

    #[test]
    fn branch_lane_messages_stay_quiet_when_steady() {
        assert_eq!(
            branch_lane_message(&branch_lane(GitBranchSyncAction::UpToDate, None)),
            None
        );
        assert_eq!(
            branch_lane_message(&branch_lane(GitBranchSyncAction::Skipped, None)),
            None
        );
        assert!(
            branch_lane_message(&branch_lane(GitBranchSyncAction::FastForwarded, None))
                .is_some_and(|line| line.contains("main") && line.contains("fast-forwarded"))
        );
        assert!(
            branch_lane_message(&branch_lane(GitBranchSyncAction::Adopted, None))
                .is_some_and(|line| line.contains("main") && line.contains("adopted"))
        );
        assert!(branch_lane_message(&branch_lane(
            GitBranchSyncAction::Paused,
            Some("branch diverged and pull.ff=only refuses non-fast-forward"),
        ))
        .is_some_and(|line| line.contains("paused") && line.contains("pull.ff=only")));
        let mut pushed = branch_lane(GitBranchSyncAction::UpToDate, None);
        assert_eq!(branch_push_message(&pushed), None);
        pushed.pushed = true;
        assert_eq!(
            branch_push_message(&pushed),
            Some("Pushed branch main to origin.".to_string())
        );
        pushed.pushed = false;
        pushed.push_detail = Some("remote advanced first; retry later".to_string());
        assert_eq!(
            branch_push_message(&pushed),
            Some("Branch main was not pushed: remote advanced first; retry later.".to_string())
        );

        let mirror =
            |remote: &str, outcome, detail: Option<&str>| vulcan_app::sync::GitMirrorPush {
                remote: GitRemote::parse(remote).expect("remote"),
                outcome,
                commit: None,
                detail: detail.map(str::to_string),
                device_backup: None,
                tags: None,
            };
        pushed.mirrors = vec![
            mirror("backup", vulcan_app::sync::GitMirrorOutcome::Pushed, None),
            mirror(
                "crucible",
                vulcan_app::sync::GitMirrorOutcome::UpToDate,
                None,
            ),
            mirror(
                "gone",
                vulcan_app::sync::GitMirrorOutcome::Failed,
                Some("unreachable"),
            ),
            mirror("later", vulcan_app::sync::GitMirrorOutcome::Planned, None),
        ];
        assert_eq!(
            mirror_messages(&pushed),
            [
                "Mirrored branch main to backup.".to_string(),
                "Mirror gone was not updated: unreachable.".to_string(),
                "Would mirror branch main to later.".to_string(),
            ]
        );

        let mut extras = mirror("backup", vulcan_app::sync::GitMirrorOutcome::UpToDate, None);
        extras.device_backup = Some(vulcan_app::sync::GitMirrorRefPush {
            reference: GitRefName::parse("refs/heads/__vulcan-sync/devices/p/d").expect("ref"),
            outcome: vulcan_app::sync::GitMirrorOutcome::Pushed,
            commit: None,
            detail: None,
        });
        extras.tags = Some(vulcan_app::sync::GitMirrorTags {
            outcome: vulcan_app::sync::GitMirrorOutcome::Rejected,
            pushed: vec!["v2".to_string(), "v4".to_string()],
            refused: vec!["v3".to_string()],
            detail: Some("`backup` holds `v3` at other objects".to_string()),
        });
        assert!(extras.problem().is_some());
        pushed.mirrors = vec![extras];
        assert_eq!(
            mirror_messages(&pushed),
            [
                "Mirrored the device backup to backup.".to_string(),
                "Mirrored 2 tags to backup.".to_string(),
                "Mirror backup was not updated: `backup` holds `v3` at other objects.".to_string(),
            ]
        );
    }

    #[test]
    fn branch_preview_message_names_an_up_to_date_branch() {
        assert_eq!(
            branch_preview_message(Some(&branch_lane(GitBranchSyncAction::UpToDate, None))),
            "branch main is up to date"
        );
    }
}

fn map_network_mode(mode: NetworkNotificationModeArg) -> NetworkNotificationMode {
    match mode {
        NetworkNotificationModeArg::Immediate => NetworkNotificationMode::Immediate,
        NetworkNotificationModeArg::Ignore => NetworkNotificationMode::Ignore,
        NetworkNotificationModeArg::Count => NetworkNotificationMode::Count,
        NetworkNotificationModeArg::Duration => NetworkNotificationMode::Duration,
    }
}

fn transport_paths(paths: &VaultPaths, wiki: Option<&str>) -> Result<VaultPaths, CliError> {
    let Some(id) = wiki else {
        return Ok(paths.clone());
    };
    let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
    let registration = registry
        .show(&WikiId::parse(id).map_err(CliError::operation)?)
        .map_err(CliError::operation)?
        .registration;
    Ok(VaultPaths::new(&registration.path))
}

/// Binds every registered Git vault whose remote accepts the device key.
fn handle_bind_all(
    cli: &Cli,
    remote: &str,
    mode: vulcan_app::sync_transport::GitConfigMode,
    dry_run: bool,
) -> Result<(), CliError> {
    use std::path::Path;
    use vulcan_app::device_config::DeviceConfigStore;
    use vulcan_app::device_identity::DeviceIdentityStore;
    use vulcan_app::sync_state::SyncStateStore;
    use vulcan_app::sync_transport::probe_device_key;
    use vulcan_app::sync_transport_all::{bind_all, BindAllEnvironment, BindOutcome, BindVault};
    let remote = GitRemote::parse(remote).map_err(CliError::operation)?;
    let vaults = WikiRegistry::user_default()
        .map_err(CliError::operation)?
        .list(None)
        .map_err(CliError::operation)?
        .into_iter()
        .filter(|status| {
            status.available && status.registration.sync_backend.as_deref() == Some("git")
        })
        .map(|status| {
            let registration = status.registration;
            let paths = VaultPaths::new(&registration.path);
            let profile = cli
                .permissions
                .as_deref()
                .or(registration.permissions_profile.as_deref());
            let blocked = resolve_permission_profile(&paths, profile)
                .map_err(|error| error.to_string())
                .and_then(|selection| {
                    ProfilePermissionGuard::new(&paths, selection)
                        .check_git()
                        .map_err(|error| error.to_string())
                })
                .err();
            BindVault {
                wiki: registration.id.to_string(),
                paths,
                blocked,
            }
        })
        .collect::<Vec<_>>();
    let device_config = DeviceConfigStore::user_default()
        .and_then(|store| store.load())
        .map_err(CliError::operation)?;
    let state = SyncStateStore::user_default().map_err(CliError::operation)?;
    let executable = std::env::current_exe().map_err(CliError::operation)?;
    let identity = DeviceIdentityStore::user_default().map_err(CliError::operation)?;
    let probe = |remote: &str, dir: &Path| probe_device_key(&identity, remote, Some(dir));
    let environment = BindAllEnvironment {
        device_config: &device_config,
        identity: &identity,
        state: &state,
        executable: &executable,
        probe: &probe,
        remote_url_override: None,
    };
    let report =
        bind_all(&environment, &vaults, &remote, mode, dry_run).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        print_json(&report)?;
    } else {
        for entry in &report.wikis {
            let verb = match (entry.outcome, report.dry_run) {
                (BindOutcome::Bound, true) => "would bind",
                (BindOutcome::Bound, false) => "bound",
                (BindOutcome::Already, _) => "already bound",
                (BindOutcome::Skipped, _) => "skipped",
                (BindOutcome::Failed, _) => "FAILED",
            };
            println!("{}: {verb}", entry.wiki);
            if let Some(reason) = &entry.reason {
                println!("  {reason}");
            }
        }
        println!(
            "\n{} bound, {} already bound, {} skipped, {} failed",
            report.bound, report.already, report.skipped, report.failed
        );
    }
    if report.failed > 0 {
        return Err(CliError::operation(format!(
            "{} of {} vaults failed; the others were not affected",
            report.failed,
            report.wikis.len()
        )));
    }
    Ok(())
}

fn handle_sync_transport_test(
    cli: &Cli,
    paths: &VaultPaths,
    wiki: Option<&str>,
    remote: &str,
    verbose: bool,
) -> Result<(), CliError> {
    let paths = transport_paths(paths, wiki)?;
    let report =
        vulcan_app::sync_transport::test_transport(&paths, remote).map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "binding: {:?}; core.sshCommand: {:?}",
                report.status.state, report.status.git_config
            );
            for (label, probe) in [("vulcan", &report.vulcan), ("plain git", &report.plain_git)] {
                let outcome = match &probe.outcome {
                    vulcan_app::sync_transport::ProbeOutcome::Accepted => "reached".to_string(),
                    vulcan_app::sync_transport::ProbeOutcome::Denied(detail) => {
                        format!("refused: {detail}")
                    }
                    vulcan_app::sync_transport::ProbeOutcome::Unreachable(detail) => {
                        format!("unreachable: {detail}")
                    }
                };
                println!("{label}: {outcome}");
                if verbose {
                    println!(
                        "  ssh: {}",
                        probe
                            .ssh_command
                            .as_deref()
                            .unwrap_or("ssh as configured outside the repository")
                    );
                }
            }
            if let Some(diagnostic) = &report.status.diagnostic {
                println!("note: {diagnostic}");
            }
            Ok(())
        }
    }
}

fn handle_sync_transport(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SyncTransportCommand,
) -> Result<(), CliError> {
    use vulcan_app::sync_transport::{bind_transport, transport_status, unbind_transport};
    match command {
        SyncTransportCommand::Bind {
            wiki,
            all_wikis,
            remote,
            git_config,
            no_git_config,
            dry_run,
        } => {
            let mode = match (git_config, no_git_config) {
                (_, true) => vulcan_app::sync_transport::GitConfigMode::Skip,
                (true, false) => vulcan_app::sync_transport::GitConfigMode::Require,
                (false, false) => vulcan_app::sync_transport::GitConfigMode::Auto,
            };
            if *all_wikis {
                return handle_bind_all(cli, remote, mode, *dry_run);
            }
            let paths = transport_paths(paths, wiki.as_deref())?;
            let report =
                bind_transport(&paths, remote, mode, *dry_run).map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    let verb = match (report.dry_run, report.changed) {
                        (_, false) => "already bound",
                        (true, true) => "would bind",
                        (false, true) => "bound",
                    };
                    println!("{verb} Git transport to device key {}", report.device_id);
                    if report.git_config_written {
                        println!("core.sshCommand set, so plain `git` in this repository uses the device key too");
                    }
                    if report.git_config_removed {
                        println!("removed the Vulcan-owned core.sshCommand");
                    }
                    if let Some(note) = &report.git_config_skipped {
                        println!("note: {note}");
                    }
                    Ok(())
                }
            }
        }
        SyncTransportCommand::Status { wiki } => {
            let paths = transport_paths(paths, wiki.as_deref())?;
            let report = transport_status(&paths).map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    println!("transport: {:?}", report.state);
                    if let Some(id) = &report.bound_device_id {
                        println!("device: {id}");
                    }
                    println!("core.sshCommand: {:?}", report.git_config);
                    if let Some(diagnostic) = &report.diagnostic {
                        println!("note: {diagnostic}");
                    }
                    Ok(())
                }
            }
        }
        SyncTransportCommand::Test {
            wiki,
            remote,
            show_commands,
        } => handle_sync_transport_test(cli, paths, wiki.as_deref(), remote, *show_commands),
        SyncTransportCommand::Unbind { wiki, dry_run } => {
            let paths = transport_paths(paths, wiki.as_deref())?;
            let report = unbind_transport(&paths, *dry_run).map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    if report.was_bound {
                        println!(
                            "{} Git transport binding{}",
                            if report.dry_run {
                                "would remove"
                            } else {
                                "removed"
                            },
                            if report.git_config_removed {
                                " and Vulcan-owned core.sshCommand"
                            } else {
                                ""
                            }
                        );
                    } else {
                        println!("no Git transport binding");
                    }
                    Ok(())
                }
            }
        }
    }
}

fn read_public_key_input(source: &std::path::Path) -> Result<String, CliError> {
    use std::io::Read;
    const LIMIT: u64 = 8 * 1024;
    let mut text = String::new();
    let from_stdin = source == std::path::Path::new("-");
    let read = if from_stdin {
        std::io::stdin().take(LIMIT + 1).read_to_string(&mut text)
    } else {
        std::fs::File::open(source).and_then(|file| file.take(LIMIT + 1).read_to_string(&mut text))
    };
    read.map_err(|error| {
        let name = if from_stdin {
            "standard input".to_string()
        } else {
            source.display().to_string()
        };
        CliError::operation(public_key_read_message(&name, &error))
    })?;
    if text.len() as u64 > LIMIT {
        return Err(CliError::operation("public key input is too large"));
    }
    Ok(text)
}

fn public_key_read_message(name: &str, error: &std::io::Error) -> String {
    let mut message = format!("failed to read public key from {name}: {error}");
    if error.kind() == std::io::ErrorKind::NotFound {
        message.push_str(
            "; --public-key takes the path of a file holding the key (or `-` for stdin), \
             not the key text itself",
        );
    }
    message
}

fn print_registration_change(
    output: OutputFormat,
    report: &RegistrationChangeReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    let verb = match (report.action, report.dry_run) {
        (RegistrationAction::Created, true) => "would register",
        (RegistrationAction::Created, false) => "registered",
        (RegistrationAction::Updated, true) => "would update",
        (RegistrationAction::Updated, false) => "updated",
        (RegistrationAction::Unchanged, _) => "unchanged:",
        (RegistrationAction::Removed, true) => "would remove",
        (RegistrationAction::Removed, false) => "removed",
    };
    println!("{verb} {}", report.device_id);
    if let Some(fingerprint) = &report.fingerprint {
        println!("  Key fingerprint: {fingerprint}");
    }
    if let Some(status) = report.status {
        println!("  Status: {}", registration_status_label(status));
    }
    Ok(())
}

fn registration_status_label(status: RegistrationStatus) -> &'static str {
    match status {
        RegistrationStatus::Placeholder => "placeholder (device has not synced yet)",
        RegistrationStatus::Registered => "registered",
        RegistrationStatus::Revoked => "revoked",
    }
}

/// The status plus whether the device's own signature backs the record.
fn entry_status_label(entry: &vulcan_app::sync_registration::RegistrationSummary) -> String {
    let base = registration_status_label(entry.status);
    match (entry.status, entry.signed) {
        (RegistrationStatus::Registered, true) => format!("{base}, signed by the device"),
        (RegistrationStatus::Registered, false) => {
            format!("{base}, unsigned (the device signs it on its next sync)")
        }
        _ => base.to_owned(),
    }
}

fn print_registrations(report: &RegistrationListReport) {
    println!();
    match report.observation {
        RegistrationObservation::Observed => println!("Registrations (remote): {}", report.count),
        RegistrationObservation::NotRequested => {
            println!(
                "Registrations (last fetched copies, --offline): {}",
                report.count
            );
        }
        RegistrationObservation::Unavailable => println!(
            "Registrations (remote unavailable; last fetched copies): {}",
            report.count
        ),
    }
    for entry in &report.registrations {
        println!(
            "  {}{} — {}",
            entry.device_id,
            if entry.current_device {
                " (this device)"
            } else {
                ""
            },
            entry_status_label(entry)
        );
        if let Some(label) = &entry.label {
            println!("    Label: {label}");
        }
        println!("    Key fingerprint: {}", entry.fingerprint);
    }
    for rejected in &report.rejected {
        println!("  ignored {}: {}", rejected.reference, rejected.reason);
    }
}

#[derive(Serialize)]
struct ForgeShowReport {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<vulcan_app::sync_forge::ForgeConfig>,
    /// Whether the configured token variable is currently set; never its value.
    token_env_set: bool,
    /// Local OAuth login state; never a token.
    #[cfg(feature = "web")]
    #[serde(skip_serializing_if = "Option::is_none")]
    oauth: Option<vulcan_app::sync_forge::ForgeOAuthStatus>,
}

/// Explicit forge settings from the command line.
struct ForgeSetArgs<'a> {
    kind: crate::cli::ForgeKindArg,
    url: &'a str,
    repo: &'a str,
    token_env: Option<&'a str>,
    oauth_client_id: Option<&'a str>,
    dry_run: bool,
}

fn forge_kind(kind: crate::cli::ForgeKindArg) -> vulcan_app::sync_forge::ForgeKind {
    match kind {
        crate::cli::ForgeKindArg::Forgejo => vulcan_app::sync_forge::ForgeKind::Forgejo,
    }
}

fn handle_forge_set(
    cli: &Cli,
    paths: &VaultPaths,
    args: &ForgeSetArgs<'_>,
) -> Result<(), CliError> {
    use vulcan_app::sync_forge::{set_forge_config, ForgeConfig};
    let config = ForgeConfig::new(
        forge_kind(args.kind),
        args.url,
        args.repo,
        args.token_env,
        args.oauth_client_id,
    )
    .map_err(CliError::operation)?;
    let report = set_forge_config(paths, &config, args.dry_run).map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{} forge settings for {} at {}",
                match (report.dry_run, report.changed) {
                    (_, false) => "unchanged:",
                    (true, true) => "would save",
                    (false, true) => "saved",
                },
                config.repo,
                config.url
            );
            print_forge_credentials(&config);
            Ok(())
        }
    }
}

fn print_forge_credentials(config: &vulcan_app::sync_forge::ForgeConfig) {
    if let Some(client_id) = &config.oauth_client_id {
        println!("OAuth client ID: {client_id}");
    }
    if let Some(name) = &config.token_env {
        println!("API token is read from ${name}");
    }
}

fn handle_forge_init(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    target: &crate::SyncTargetArgs,
    request: &vulcan_app::sync_forge::ForgeInitRequest,
) -> Result<(), CliError> {
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    check_sync_permission(cli, &paths, registration_profile.as_deref())?;
    let remote = GitRemote::parse(&target.remote).map_err(CliError::operation)?;
    let report = vulcan_app::sync_forge::forge_init(&paths, &remote, request)
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    match &report.derived {
        Some(derived) => println!(
            "Git remote `{}` implies forge {} and repository {}",
            report.remote, derived.url, derived.repo
        ),
        None => println!("Git remote `{}` does not imply a forge.", report.remote),
    }
    if let Some(shared) = &report.shared {
        println!("Shared settings on the remote (published by anyone who can push):");
        println!("  kind: {:?}", shared.settings.kind);
        if let Some(url) = &shared.settings.api_url {
            println!("  API URL: {url}");
        }
        if let Some(client_id) = &shared.settings.oauth_client_id {
            println!("  OAuth client ID: {client_id}");
        }
    }
    if let Some(config) = &report.config {
        println!(
            "{} forge settings: {:?} {} at {}",
            if report.saved {
                "Saved"
            } else if report.dry_run {
                "Would save"
            } else {
                "Already saved:"
            },
            config.kind,
            config.repo,
            config.url
        );
        print_forge_credentials(config);
    }
    if report.published {
        println!("Published the shared settings to the remote.");
    }
    if let Some(note) = &report.note {
        println!("{note}");
    }
    Ok(())
}

fn handle_forge_show(cli: &Cli, paths: &VaultPaths) -> Result<(), CliError> {
    use vulcan_app::sync_forge::show_forge_config;
    let config = show_forge_config(paths).map_err(CliError::operation)?;
    let report = ForgeShowReport {
        version: 1,
        token_env_set: config.as_ref().is_some_and(|config| {
            config
                .token_env
                .as_ref()
                .is_some_and(|name| std::env::var_os(name).is_some())
        }),
        #[cfg(feature = "web")]
        oauth: config.as_ref().and_then(|config| {
            vulcan_app::sync_forge::forge_oauth_status(config)
                .ok()
                .flatten()
        }),
        config,
    };
    match (cli.output, &report.config) {
        (OutputFormat::Json, _) => print_json(&report),
        (_, None) => {
            println!("No forge is configured. Use `vulcan sync forge set`.");
            Ok(())
        }
        (_, Some(config)) => {
            println!("forgejo {} at {}", config.repo, config.url);
            if let Some(client_id) = &config.oauth_client_id {
                println!("OAuth client ID: {client_id}");
                #[cfg(feature = "web")]
                match &report.oauth {
                    Some(status) if status.logged_in && status.access_token_expired => println!(
                        "OAuth login: access token expired{}",
                        if status.has_refresh_token {
                            " (refreshes automatically)"
                        } else {
                            "; run `vulcan sync forge login`"
                        }
                    ),
                    Some(status) if status.logged_in => println!(
                        "OAuth login: active, access token valid for {} more seconds",
                        status.expires_in_seconds.unwrap_or(0)
                    ),
                    _ => println!("OAuth login: not logged in; run `vulcan sync forge login`"),
                }
            }
            if let Some(name) = &config.token_env {
                println!(
                    "Token variable ${name}: {}",
                    if report.token_env_set {
                        "set"
                    } else {
                        "not set"
                    }
                );
            }
            Ok(())
        }
    }
}

#[cfg(feature = "web")]
fn handle_forge_login(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    no_browser: bool,
    timeout_seconds: u64,
) -> Result<(), CliError> {
    use vulcan_app::sync_forge::{forge_login, open_in_browser, show_forge_config};
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    let config = show_forge_config(&paths)
        .map_err(CliError::operation)?
        .ok_or_else(|| {
            CliError::operation(
                "no forge is configured for this vault; run `vulcan sync forge init`",
            )
        })?;
    let profile = cli
        .permissions
        .as_deref()
        .or(registration_profile.as_deref());
    let selection = resolve_permission_profile(&paths, profile).map_err(CliError::operation)?;
    ProfilePermissionGuard::new(&paths, selection)
        .check_network(&config.url)
        .map_err(CliError::operation)?;
    let announce = |url: &str| {
        // Progress goes to stderr so JSON output stays machine-readable.
        eprintln!("Approve the login in your browser. If it does not open, visit:\n  {url}\nWaiting for the redirect to 127.0.0.1 ...");
        if !no_browser {
            let _ = open_in_browser(url);
        }
    };
    let report = forge_login(&config, Duration::from_secs(timeout_seconds), &announce)
        .map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "Logged in to {} (access token valid for {} s{}).",
                report.origin,
                report.expires_in_seconds,
                if report.has_refresh_token {
                    ", refreshes automatically"
                } else {
                    ""
                }
            );
            Ok(())
        }
    }
}

#[cfg(not(feature = "web"))]
fn handle_forge_login(
    _cli: &Cli,
    _selected_paths: &VaultPaths,
    _wiki: Option<&str>,
    _no_browser: bool,
    _timeout_seconds: u64,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "this build has no forge support; rebuild with the `web` feature",
    ))
}

#[cfg(feature = "web")]
fn handle_forge_logout(cli: &Cli, paths: &VaultPaths) -> Result<(), CliError> {
    use vulcan_app::sync_forge::{forge_logout, show_forge_config};
    let config = show_forge_config(paths)
        .map_err(CliError::operation)?
        .ok_or_else(|| CliError::operation("no forge is configured for this vault"))?;
    let report = forge_logout(&config).map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{}",
                if report.removed {
                    "Removed the local login."
                } else {
                    "There was no local login."
                }
            );
            println!("{}", report.note);
            Ok(())
        }
    }
}

#[cfg(not(feature = "web"))]
fn handle_forge_logout(_cli: &Cli, _paths: &VaultPaths) -> Result<(), CliError> {
    Err(CliError::operation(
        "this build has no forge support; rebuild with the `web` feature",
    ))
}

fn handle_forge_clear(cli: &Cli, paths: &VaultPaths, dry_run: bool) -> Result<(), CliError> {
    use vulcan_app::sync_forge::clear_forge_config;
    let report = clear_forge_config(paths, dry_run).map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{}",
                match (report.dry_run, report.changed) {
                    (_, false) => "no forge settings were saved",
                    (true, true) => "would remove the saved forge settings",
                    (false, true) => "removed the saved forge settings",
                }
            );
            Ok(())
        }
    }
}

/// Unpacks `sync forge init` and runs it.
fn handle_forge_init_command(
    cli: &Cli,
    selected_paths: &VaultPaths,
    command: &SyncForgeCommand,
) -> Result<(), CliError> {
    let SyncForgeCommand::Init {
        kind,
        url,
        repo,
        token_env,
        oauth_client_id,
        adopt,
        publish,
        allow_other_host,
        wiki,
        target,
        dry_run,
    } = command
    else {
        unreachable!("only `sync forge init` is routed here")
    };
    handle_forge_init(
        cli,
        selected_paths,
        wiki.as_deref(),
        target,
        &vulcan_app::sync_forge::ForgeInitRequest {
            kind: kind.map(forge_kind),
            url: url.clone(),
            repo: repo.clone(),
            token_env: token_env.clone(),
            oauth_client_id: oauth_client_id.clone(),
            adopt: *adopt,
            publish: *publish,
            allow_other_host: *allow_other_host,
            dry_run: *dry_run,
        },
    )
}

fn handle_sync_forge(
    cli: &Cli,
    selected_paths: &VaultPaths,
    command: &SyncForgeCommand,
) -> Result<(), CliError> {
    match command {
        SyncForgeCommand::Set {
            kind,
            url,
            repo,
            token_env,
            oauth_client_id,
            wiki,
            dry_run,
        } => {
            let paths = transport_paths(selected_paths, wiki.as_deref())?;
            handle_forge_set(
                cli,
                &paths,
                &ForgeSetArgs {
                    kind: *kind,
                    url,
                    repo,
                    token_env: token_env.as_deref(),
                    oauth_client_id: oauth_client_id.as_deref(),
                    dry_run: *dry_run,
                },
            )
        }
        SyncForgeCommand::Init { .. } => handle_forge_init_command(cli, selected_paths, command),
        SyncForgeCommand::Show { wiki } => {
            let paths = transport_paths(selected_paths, wiki.as_deref())?;
            handle_forge_show(cli, &paths)
        }
        SyncForgeCommand::Login {
            wiki,
            no_browser,
            timeout_seconds,
        } => handle_forge_login(
            cli,
            selected_paths,
            wiki.as_deref(),
            *no_browser,
            *timeout_seconds,
        ),
        SyncForgeCommand::AuthorizeSelf {
            wiki,
            label,
            dry_run,
        } => handle_forge_authorize_self(
            cli,
            selected_paths,
            wiki.as_deref(),
            label.as_deref(),
            *dry_run,
        ),
        SyncForgeCommand::Logout { wiki } => {
            let paths = transport_paths(selected_paths, wiki.as_deref())?;
            handle_forge_logout(cli, &paths)
        }
        SyncForgeCommand::Clear { wiki, dry_run } => {
            let paths = transport_paths(selected_paths, wiki.as_deref())?;
            handle_forge_clear(cli, &paths, *dry_run)
        }
        SyncForgeCommand::Sync {
            wiki,
            all_wikis,
            target,
            dry_run,
        } => handle_forge_sync(
            cli,
            selected_paths,
            wiki.as_deref(),
            *all_wikis,
            target,
            *dry_run,
        ),
    }
}

#[cfg(feature = "web")]
fn handle_forge_sync(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    all_wikis: bool,
    target: &crate::SyncTargetArgs,
    dry_run: bool,
) -> Result<(), CliError> {
    if all_wikis {
        return handle_forge_sync_all(cli, target, dry_run);
    }
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    let report = forge_sync_one(
        cli,
        &paths,
        registration_profile.as_deref(),
        target,
        dry_run,
    )?;
    print_forge_sync(cli.output, &report)
}

/// One vault's forge sync: its own settings, permission profile, and token.
#[cfg(feature = "web")]
fn forge_sync_one(
    cli: &Cli,
    paths: &VaultPaths,
    registration_profile: Option<&str>,
    target: &crate::SyncTargetArgs,
    dry_run: bool,
) -> Result<vulcan_app::sync_forge::ForgeSyncReport, CliError> {
    let (config, adapter) = forge_adapter(cli, paths, registration_profile, true)?;
    let remote = GitRemote::parse(&target.remote).map_err(CliError::operation)?;
    vulcan_app::sync_forge::forge_sync(paths, &remote, &adapter, &config.repo, dry_run)
        .map_err(CliError::operation)
}

/// The vault's forge settings and an authenticated adapter: permissions are
/// checked, then the credential chain (OAuth login first, then the token
/// variable) is resolved. `check_git` is false for commands that never touch
/// the Git remote.
#[cfg(feature = "web")]
pub(crate) fn forge_adapter(
    cli: &Cli,
    paths: &VaultPaths,
    registration_profile: Option<&str>,
    check_git: bool,
) -> Result<
    (
        vulcan_app::sync_forge::ForgeConfig,
        vulcan_app::sync_forge::ForgejoDeployKeys,
    ),
    CliError,
> {
    use vulcan_app::sync_forge::{resolve_forge_credential, show_forge_config, ForgejoDeployKeys};
    let config = show_forge_config(paths)
        .map_err(CliError::operation)?
        .ok_or_else(|| {
            CliError::operation(
                "no forge is configured for this vault; run `vulcan sync forge init`",
            )
        })?;
    let profile = cli.permissions.as_deref().or(registration_profile);
    let selection = resolve_permission_profile(paths, profile).map_err(CliError::operation)?;
    let guard = ProfilePermissionGuard::new(paths, selection);
    if check_git {
        guard.check_git().map_err(CliError::operation)?;
    }
    guard
        .check_network(&config.url)
        .map_err(CliError::operation)?;
    let credential = resolve_forge_credential(&config, &|name| std::env::var(name).ok())
        .map_err(CliError::operation)?;
    let adapter = match config.kind {
        vulcan_app::sync_forge::ForgeKind::Forgejo => {
            ForgejoDeployKeys::new(&config, credential.token.as_str(), Duration::from_secs(30))
                .map_err(CliError::operation)?
        }
    };
    Ok((config, adapter))
}

#[cfg(feature = "web")]
fn handle_forge_authorize_self(
    cli: &Cli,
    selected_paths: &VaultPaths,
    wiki: Option<&str>,
    label: Option<&str>,
    dry_run: bool,
) -> Result<(), CliError> {
    use vulcan_app::device_identity::{DeviceIdentityStatus, DeviceIdentityStore};
    use vulcan_app::sync_forge::AuthorizeAction;
    let (paths, registration_profile, _) = resolve_sync_paths(selected_paths, wiki)?;
    let identity = DeviceIdentityStore::user_default().map_err(CliError::operation)?;
    let report = identity.inspect();
    let (DeviceIdentityStatus::Ready, Some(device_id)) = (report.status, report.device_id) else {
        return Err(CliError::operation(
            "this installation has no usable device identity; run `vulcan device init`",
        ));
    };
    let public_key = identity.public_key().map_err(CliError::operation)?;
    let (config, adapter) = forge_adapter(cli, &paths, registration_profile.as_deref(), false)?;
    let report = vulcan_app::sync_forge::authorize_device(
        &adapter,
        &config.repo,
        &device_id,
        &public_key,
        label,
        dry_run,
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    println!(
        "{} for {}: {} ({})",
        match (report.action, report.dry_run) {
            (AuthorizeAction::AlreadyPresent, _) => "Already authorized",
            (AuthorizeAction::Added, true) => "Would authorize",
            (AuthorizeAction::Added, false) => "Authorized",
            (AuthorizeAction::Replaced, true) => "Would replace a read-only key",
            (AuthorizeAction::Replaced, false) => "Replaced a read-only key",
        },
        report.repo,
        report.device_id,
        report.fingerprint
    );
    Ok(())
}

#[cfg(not(feature = "web"))]
fn handle_forge_authorize_self(
    _cli: &Cli,
    _selected_paths: &VaultPaths,
    _wiki: Option<&str>,
    _label: Option<&str>,
    _dry_run: bool,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "this build has no forge support; rebuild with the `web` feature",
    ))
}

#[cfg(feature = "web")]
#[derive(Serialize)]
struct ForgeSyncAllEntry {
    wiki_id: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<vulcan_app::sync_forge::ForgeSyncReport>,
}

#[cfg(feature = "web")]
#[derive(Serialize)]
struct ForgeSyncAllReport {
    version: u32,
    dry_run: bool,
    wikis: Vec<ForgeSyncAllEntry>,
    synced: usize,
    skipped: usize,
    failed: usize,
}

/// Iterates registered Git vaults. Each is independent: a failure in one never
/// affects another, and no vault's settings or approvals apply to another.
#[cfg(feature = "web")]
fn handle_forge_sync_all(
    cli: &Cli,
    target: &crate::SyncTargetArgs,
    dry_run: bool,
) -> Result<(), CliError> {
    use vulcan_app::sync_forge::show_forge_config;
    let registrations = WikiRegistry::user_default()
        .map_err(CliError::operation)?
        .list(None)
        .map_err(CliError::operation)?;
    let mut wikis = Vec::new();
    for status in registrations {
        let registration = status.registration;
        let mut entry = ForgeSyncAllEntry {
            wiki_id: registration.id.to_string(),
            outcome: "skipped",
            reason: None,
            report: None,
        };
        if !status.available {
            entry.reason = Some("registered vault path is unavailable".to_owned());
        } else if registration.sync_backend.as_deref() != Some("git") {
            entry.reason = Some("registration does not use the Git sync backend".to_owned());
        } else {
            let paths = VaultPaths::new(&registration.path);
            match show_forge_config(&paths) {
                Ok(None) => entry.reason = Some("no forge is configured".to_owned()),
                Err(error) => {
                    entry.outcome = "failed";
                    entry.reason = Some(error.to_string());
                }
                Ok(Some(_)) => match forge_sync_one(
                    cli,
                    &paths,
                    registration.permissions_profile.as_deref(),
                    target,
                    dry_run,
                ) {
                    Ok(report) => {
                        entry.outcome = if report.failed > 0 {
                            "failed"
                        } else {
                            "synced"
                        };
                        entry.report = Some(report);
                    }
                    Err(error) => {
                        entry.outcome = "failed";
                        entry.reason = Some(error.to_string());
                    }
                },
            }
        }
        wikis.push(entry);
    }
    let count = |outcome: &str| {
        wikis
            .iter()
            .filter(|entry| entry.outcome == outcome)
            .count()
    };
    let report = ForgeSyncAllReport {
        version: 1,
        dry_run,
        synced: count("synced"),
        skipped: count("skipped"),
        failed: count("failed"),
        wikis,
    };
    if cli.output == OutputFormat::Json {
        print_json(&report)?;
    } else {
        for entry in &report.wikis {
            println!("\nWiki {} — {}", entry.wiki_id, entry.outcome);
            if let Some(reason) = &entry.reason {
                println!("  {reason}");
            }
            if let Some(single) = &entry.report {
                print_forge_sync(OutputFormat::Human, single)?;
            }
        }
        println!(
            "\n{} synced, {} skipped, {} failed",
            report.synced, report.skipped, report.failed
        );
    }
    if report.failed > 0 {
        return Err(CliError::operation(format!(
            "{} of {} vaults failed; the others were not affected",
            report.failed,
            report.wikis.len()
        )));
    }
    Ok(())
}

#[cfg(not(feature = "web"))]
fn handle_forge_sync(
    _cli: &Cli,
    _selected_paths: &VaultPaths,
    _wiki: Option<&str>,
    _all_wikis: bool,
    _target: &crate::SyncTargetArgs,
    _dry_run: bool,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "this build has no forge support; rebuild with the `web` feature",
    ))
}

#[cfg(feature = "web")]
fn print_forge_sync(
    output: OutputFormat,
    report: &vulcan_app::sync_forge::ForgeSyncReport,
) -> Result<(), CliError> {
    use vulcan_app::sync_forge::{ForgeSyncAction, ForgeSyncResult};
    if output == OutputFormat::Json {
        return print_json(report);
    }
    println!(
        "Deploy keys for {} {}",
        report.repo,
        if report.dry_run { "(dry run)" } else { "" }
    );
    if report.entries.is_empty() {
        println!("No device registrations to install.");
    }
    for entry in &report.entries {
        let action = match (entry.action, entry.result) {
            (ForgeSyncAction::Add, ForgeSyncResult::Planned) => "would add",
            (ForgeSyncAction::Add, ForgeSyncResult::Applied) => "added",
            (ForgeSyncAction::Replace, ForgeSyncResult::Planned) => "would replace",
            (ForgeSyncAction::Replace, ForgeSyncResult::Applied) => "replaced",
            (ForgeSyncAction::Remove, ForgeSyncResult::Planned) => "would remove",
            (ForgeSyncAction::Remove, ForgeSyncResult::Applied) => "removed",
            (_, ForgeSyncResult::Failed) => "FAILED",
            (ForgeSyncAction::Present, _) => "present",
            (ForgeSyncAction::AlreadyAbsent, _) => "already absent",
            (ForgeSyncAction::ForeignKeyKept, _) => "left alone",
            _ => "unchanged",
        };
        println!("  {action}: {} ({})", entry.device_id, entry.fingerprint);
        if let Some(detail) = &entry.detail {
            println!("    {detail}");
        }
    }
    for orphan in &report.orphans {
        println!(
            "  orphan (not removed): key {} \"{}\" matches no registration; revoke or unregister the device, or remove it at the forge",
            orphan.key_id, orphan.title
        );
    }
    if report.foreign_keys > 0 {
        println!(
            "{} other deploy key(s) are not managed by Vulcan and were not touched.",
            report.foreign_keys
        );
    }
    if report.ignored_registrations > 0 {
        println!(
            "{} malformed registration(s) were ignored.",
            report.ignored_registrations
        );
    }
    if report.failed > 0 {
        println!(
            "{} key change(s) failed; re-run to converge.",
            report.failed
        );
    }
    Ok(())
}

/// Logs a failed direct run of the vault at `paths`.
fn record_direct_failure(paths: &VaultPaths, error: &vulcan_app::AppError) {
    let wiki = crate::registered_directory_for_path(paths.vault_root())
        .ok()
        .flatten()
        .map(|registration| registration.id.to_string());
    let sync_error = error.sync_error();
    record_failure(
        &SyncFailureRecord::new(
            SyncFailureOrigin::Direct,
            "failed",
            paths.vault_root(),
            &error.to_string(),
        )
        .with_wiki(wiki.as_deref())
        .with_category(
            sync_error.map(|sync| sync.category),
            sync_error.is_some_and(|sync| sync.retryable),
        ),
    );
}

/// Logs the failed items of a direct registered run, as the daemon logs its
/// jobs, so Termux and terminal runs leave the same trail.
fn record_registered_failures(report: &RegisteredSyncReport) {
    for item in &report.items {
        let Some(error) = item.error.as_deref() else {
            continue;
        };
        record_failure(
            &SyncFailureRecord::new(SyncFailureOrigin::Direct, "failed", &item.path, error)
                .with_wiki(Some(item.wiki_id.as_str()))
                .with_category(item.error_category, item.error_retryable),
        );
    }
}

fn record_failure(record: &SyncFailureRecord) {
    if let Some(warning) = vulcan_app::sync_failures::record_sync_failure(record) {
        eprintln!("warning: {warning}");
    }
}

#[derive(Serialize)]
struct SyncFailureEntry<'a> {
    #[serde(flatten)]
    record: &'a SyncFailureRecord,
    summary: String,
}

#[derive(Serialize)]
struct SyncFailuresReport<'a> {
    path: &'a std::path::Path,
    failures: Vec<SyncFailureEntry<'a>>,
}

/// `sync failures`: the newest recorded failures, filtered by wiki or job.
fn handle_sync_failures(
    cli: &Cli,
    wiki: Option<&str>,
    job: Option<&str>,
    summary: bool,
) -> Result<(), CliError> {
    let log = SyncFailureLog::user_default().ok_or_else(|| {
        CliError::operation(
            "cannot determine the Vulcan user state directory; set XDG_STATE_HOME or HOME",
        )
    })?;
    let mut records = log.read().map_err(CliError::operation)?;
    records.retain(|record| {
        wiki.is_none_or(|wiki| record.wiki_id.as_deref() == Some(wiki))
            && job.is_none_or(|job| record.job_id.as_deref() == Some(job))
    });
    records.reverse();
    records.truncate(cli.limit.unwrap_or(10));
    if cli.output == OutputFormat::Json {
        return print_json(&SyncFailuresReport {
            path: log.path(),
            failures: records
                .iter()
                .map(|record| SyncFailureEntry {
                    record,
                    summary: record.summary(),
                })
                .collect(),
        });
    }
    if summary {
        for record in &records {
            println!("{}", record.summary());
        }
        return Ok(());
    }
    if records.is_empty() {
        println!("No recorded sync failures.");
        return Ok(());
    }
    for (index, record) in records.iter().enumerate() {
        if index > 0 {
            println!();
        }
        let category = record.category.map_or(String::new(), |category| {
            format!(" ({})", format!("{category:?}").to_ascii_lowercase())
        });
        let origin = match record.origin {
            SyncFailureOrigin::Daemon => "daemon",
            SyncFailureOrigin::Direct => "sync run",
        };
        let job = record
            .job_id
            .as_deref()
            .map_or(String::new(), |job| format!(", job {job}"));
        println!(
            "{}  {}  {}{category}  [{origin}{job}]",
            record.recorded_at,
            record.wiki_id.as_deref().unwrap_or("<unregistered>"),
            record.outcome,
        );
        println!("  vault: {}", record.vault.display());
        for line in record.message.lines() {
            println!("  {line}");
        }
    }
    Ok(())
}
